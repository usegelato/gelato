//! What installing connects to the system beyond the basics, and how it copes when Windows
//! gets in the way.

mod common;

use std::path::Path;

use common::{Run, World, run_cmd, zip};
use serde_json::{Value, json};

/// Serves a zip of `files` and writes manifest `app` with it plus `fields`.
fn app(world: &World, name: &str, files: &[(&str, &[u8])], fields: &Value) {
    let (url, hash) = world.serve(&format!("/{name}.zip"), zip(files));
    let mut manifest = json!({ "version": "1", "url": url, "hash": hash });
    for (key, value) in fields.as_object().unwrap() {
        manifest[key] = value.clone();
    }
    world.manifest("local", name, &manifest);
}

#[test]
fn installer_and_uninstaller_programs_run_with_their_arguments() {
    let world = World::new();
    let mark = world.dir.path().join("mark");
    std::fs::create_dir_all(&mark).unwrap();
    let setup = b"@echo %* > \"%~dp0installed.txt\"\r\n";
    let uninstall = format!("@echo %* > \"{}\\uninstalled.txt\"\r\n", mark.display());
    app(
        &world,
        "inst",
        &[("setup.cmd", setup), ("uninst.cmd", uninstall.as_bytes())],
        &json!({
            "installer": { "file": "setup.cmd", "args": ["/S", "/D=$dir"] },
            "uninstaller": { "file": "uninst.cmd", "args": ["/quiet"] },
        }),
    );
    world.ok(&["install", "inst"]);
    let current = world.current("inst");
    let args = std::fs::read_to_string(current.join("installed.txt")).unwrap();
    assert_eq!(
        args.trim(),
        format!("/S /D={}", current.display()),
        "/D= is passed unquoted"
    );
    assert!(
        !current.join("setup.cmd").exists(),
        "the installer is removed unless `keep`"
    );

    world.ok(&["uninstall", "inst"]);
    let args = std::fs::read_to_string(mark.join("uninstalled.txt")).unwrap();
    assert_eq!(args.trim(), "/quiet");
}

#[test]
fn a_failing_installer_is_reported() {
    let world = World::new();
    app(
        &world,
        "bad",
        &[("setup.cmd", b"@echo installer says no\r\n@exit /b 5\r\n")],
        &json!({ "installer": { "file": "setup.cmd" } }),
    );
    let run = world.fails(&["install", "bad"]);
    assert!(run.stderr.contains("installer says no"), "{run}");
    assert!(run.stderr.contains("exit code: 5"), "{run}");
    assert!(!world.apps().join("bad").exists());

    app(
        &world,
        "nofile",
        &[("x.txt", b"x")],
        &json!({ "installer": { "file": "missing.exe" } }),
    );
    assert!(
        world
            .fails(&["install", "nofile"])
            .stderr
            .contains("missing.exe")
    );
    app(
        &world,
        "escape",
        &[("x.txt", b"x")],
        &json!({ "installer": { "file": "..\\..\\x.exe" } }),
    );
    world.fails(&["install", "escape"]);
}

#[test]
fn powershell_modules_and_commands() {
    let world = World::new();
    app(
        &world,
        "mod",
        &[
            ("DemoMod.psm1", b"function Get-Demo { 'demo' }"),
            ("tool.ps1", b"Write-Output \"tool $args\""),
        ],
        &json!({ "psmodule": { "name": "DemoMod" }, "bin": "tool.ps1" }),
    );
    world.ok(&["install", "mod"]);
    let module = world.root.join(r"modules\DemoMod");
    assert!(module.join("DemoMod.psm1").is_file());
    let module_path = world.env_var("PSModulePath").unwrap_or_default();
    assert!(
        module_path.contains(&world.root.join("modules").display().to_string()),
        "{module_path}"
    );
    assert!(world.shims().join("tool.ps1").is_file());
    assert_eq!(run_cmd(&world.shims().join("tool.cmd")), "tool x");

    world.ok(&["uninstall", "mod"]);
    assert!(!module.exists());
    assert_eq!(World::names(&world.shims()), Vec::<String>::new());
}

#[test]
fn persisted_files_and_folders_survive_reinstalls() {
    let world = World::new();
    let fields = json!({ "persist": ["settings.ini", ["data", "store"], "logs"] });
    app(
        &world,
        "p",
        &[("settings.ini", b"default"), ("data/a.txt", b"a")],
        &fields,
    );
    world.ok(&["install", "p"]);
    let persist = world.root.join(r"persist\p");
    assert_eq!(
        std::fs::read_to_string(persist.join("settings.ini")).unwrap(),
        "default"
    );
    assert!(
        persist.join(r"store\a.txt").is_file(),
        "renamed persist target"
    );
    assert!(persist.join("logs").is_dir(), "missing folders are created");

    // Writes through the app's paths land in persist.
    std::fs::write(world.current("p").join("settings.ini"), "mine").unwrap();
    std::fs::write(world.current("p").join(r"logs\today.log"), "log").unwrap();
    world.ok(&["uninstall", "p"]);
    world.ok(&["install", "p"]);
    assert_eq!(
        std::fs::read_to_string(world.current("p").join("settings.ini")).unwrap(),
        "mine"
    );
    assert!(world.current("p").join(r"logs\today.log").is_file());
}

/// Many apps save by writing a new file and renaming it over the old one, which turns the hard
/// link to the persisted file into a file of the app's own. Its changes are saved before the
/// app's folder goes.
#[test]
fn changes_an_app_saved_past_its_persist_link_are_kept() {
    let world = World::new();
    app(
        &world,
        "p",
        &[("settings.ini", b"default"), ("data/a.txt", b"a")],
        &json!({ "persist": ["settings.ini", "data"] }),
    );
    world.ok(&["install", "p"]);
    let persist = world.root.join(r"persist\p");
    let save_atomically = |text: &str| {
        let staged = world.current("p").join("settings.ini.tmp");
        std::fs::write(&staged, text).unwrap();
        std::fs::rename(&staged, world.current("p").join("settings.ini")).unwrap();
    };
    save_atomically("saved by the app");
    assert_eq!(
        std::fs::read_to_string(persist.join("settings.ini")).unwrap(),
        "default",
        "the link is broken"
    );
    let checkup = world.ok(&["checkup"]);
    assert!(checkup.stderr.contains("no longer linked"), "{checkup}");
    assert!(checkup.stderr.contains("gelato reset p"), "{checkup}");

    let run = world.ok(&["update", "p", "--force"]);
    assert!(run.stderr.contains("Saved changes"), "{run}");
    assert_eq!(
        std::fs::read_to_string(persist.join("settings.ini")).unwrap(),
        "saved by the app"
    );
    // Linked again: a plain write reaches persist.
    std::fs::write(world.current("p").join("settings.ini"), "written").unwrap();
    assert_eq!(
        std::fs::read_to_string(persist.join("settings.ini")).unwrap(),
        "written"
    );
    assert!(!world.ok(&["checkup"]).stderr.contains("no longer linked"));

    // The same on uninstall, and for a folder the app replaced.
    save_atomically("saved again");
    let data = world.current("p").join("data");
    junction::delete(&data).unwrap();
    std::fs::remove_dir(&data).unwrap();
    std::fs::create_dir_all(data.join("sub")).unwrap();
    std::fs::write(data.join(r"sub\b.txt"), "b").unwrap();
    assert!(world.ok(&["checkup"]).stderr.contains(r"current\data"));
    world.ok(&["uninstall", "p"]);
    assert_eq!(
        std::fs::read_to_string(persist.join("settings.ini")).unwrap(),
        "saved again"
    );
    assert_eq!(
        std::fs::read_to_string(persist.join(r"data\sub\b.txt")).unwrap(),
        "b"
    );
    assert!(
        persist.join(r"data\a.txt").is_file(),
        "{:?}",
        World::names(&persist.join("data"))
    );

    // An older copy in the app doesn't overwrite newer persisted data.
    world.ok(&["install", "p"]);
    save_atomically("stale");
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(persist.join("settings.ini"), "newer").unwrap();
    world.ok(&["reset", "p"]);
    assert_eq!(
        std::fs::read_to_string(world.current("p").join("settings.ini")).unwrap(),
        "newer"
    );
}

#[test]
fn gui_programs_get_a_gui_shim() {
    let world = World::new();
    // Any console program, marked as a GUI one.
    let mut gui = std::fs::read(r"C:\Windows\System32\HOSTNAME.EXE").unwrap();
    let at = subsystem_offset(&gui);
    gui[at..at + 2].copy_from_slice(&2u16.to_le_bytes());
    app(
        &world,
        "gui",
        &[("w.exe", &gui)],
        &json!({ "bin": "w.exe" }),
    );
    world.ok(&["install", "gui"]);
    assert_eq!(
        subsystem(&world.shims().join("w.exe")),
        2,
        "IMAGE_SUBSYSTEM_WINDOWS_GUI"
    );
    assert_eq!(
        subsystem(common::ensure_shim_launcher()),
        3,
        "the launcher is a console program"
    );
}

/// Where the PE optional header keeps the subsystem.
fn subsystem_offset(pe: &[u8]) -> usize {
    let header = u32::from_le_bytes(pe[0x3c..0x40].try_into().unwrap()) as usize;
    header + 4 + 20 + 68
}

fn subsystem(exe: &Path) -> u16 {
    let pe = std::fs::read(exe).unwrap();
    let at = subsystem_offset(&pe);
    u16::from_le_bytes(pe[at..at + 2].try_into().unwrap())
}

#[test]
fn shortcuts_and_shims_to_missing_files_are_reported() {
    let world = World::new();
    app(
        &world,
        "sc",
        &[("x.txt", b"x")],
        &json!({ "shortcuts": [["missing.exe", "Missing"]] }),
    );
    let run = world.ok(&["install", "sc"]);
    assert!(
        run.stderr.contains("missing.exe"),
        "a missing shortcut target is a warning: {run}"
    );

    app(
        &world,
        "nobin",
        &[("x.txt", b"x")],
        &json!({ "bin": "missing.exe" }),
    );
    let run = world.fails(&["install", "nobin"]);
    assert!(run.stderr.contains("can't shim 'missing'"), "{run}");
    assert!(!world.apps().join("nobin").exists());
}

#[test]
fn a_file_held_open_blocks_the_update_and_nothing_breaks() {
    use std::os::windows::fs::OpenOptionsExt;

    let world = World::new();
    world.set_config("trusted_buckets", json!(["local"]));
    // The old version's uninstall steps can't be undone: they mustn't run unless the swap can.
    let marker = world.dir.path().join("uninstalled.txt");
    let pre_uninstall = format!("Set-Content -LiteralPath '{}' ran", marker.display());
    app(
        &world,
        "held",
        &[("data.txt", b"1"), ("run.cmd", b"@echo held 1\r\n")],
        &json!({ "bin": "run.cmd", "pre_uninstall": pre_uninstall }),
    );
    world.ok(&["install", "held"]);
    app(
        &world,
        "held",
        &[("data.txt", b"2"), ("run.cmd", b"@echo held 2\r\n")],
        &json!({ "bin": "run.cmd", "version": "2" }),
    );

    // Like an editor or Explorer holding a file: no sharing, not even delete.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(world.current("held").join("data.txt"))
        .unwrap();
    let run = world.fails(&["update", "held"]);
    drop(file);
    assert!(run.stderr.contains("in use"), "{run}");
    assert!(!marker.exists(), "pre_uninstall ran: {run}");
    assert_eq!(run_cmd(&world.shims().join("run.cmd")), "held 1");
    assert_eq!(World::names(&world.apps().join("held")), ["current"]);

    world.ok(&["update", "held"]);
    assert!(marker.exists());
    assert_eq!(run_cmd(&world.shims().join("run.cmd")), "held 2");
}

/// An uninstall either removes the app completely or changes nothing: a file held open stops
/// it before the uninstall steps run.
#[test]
fn a_file_held_open_blocks_the_uninstall_and_nothing_breaks() {
    use std::os::windows::fs::OpenOptionsExt;

    let world = World::new();
    world.set_config("trusted_buckets", json!(["local"]));
    let marker = world.dir.path().join("uninstalled.txt");
    let pre_uninstall = format!("Set-Content -LiteralPath '{}' ran", marker.display());
    app(
        &world,
        "held",
        &[("data.txt", b"1"), ("run.cmd", b"@echo held\r\n")],
        &json!({ "bin": "run.cmd", "pre_uninstall": pre_uninstall }),
    );
    world.ok(&["install", "held"]);

    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(world.current("held").join("data.txt"))
        .unwrap();
    let run = world.fails(&["uninstall", "held"]);
    drop(file);
    assert!(run.stderr.contains("in use"), "{run}");
    assert!(!marker.exists(), "pre_uninstall ran: {run}");
    assert_eq!(run_cmd(&world.shims().join("run.cmd")), "held");
    assert_eq!(World::names(&world.apps()), ["held"]);

    world.ok(&["uninstall", "held"]);
    assert!(marker.exists());
    assert!(!world.shims().join("run.cmd").exists());
    assert_eq!(World::names(&world.apps()), Vec::<String>::new());
}

#[test]
fn installing_twice_is_harmless() {
    let world = World::new();
    app(&world, "twice", &[("x.txt", b"x")], &json!({}));
    world.ok(&["install", "twice"]);
    let run = world.ok(&["install", "twice"]);
    assert!(run.stderr.contains("already installed"), "{run}");
}

#[test]
fn archives_that_need_helpers_depend_on_them() {
    let world = World::new();
    world.manifest(
        "local",
        "rar",
        &json!({ "version": "1", "url": "http://x/a.rar" }),
    );
    world.manifest(
        "local",
        "inno",
        &json!({ "version": "1", "url": "http://x/setup.exe", "innosetup": true }),
    );
    let run = world.fails(&["install", "rar"]);
    assert!(run.stderr.contains("'7zip'"), "{run}");

    for helper in ["7zip", "innounp"] {
        world.manifest(
            "local",
            helper,
            &json!({ "version": "1", "url": "http://x/h.zip" }),
        );
    }
    let depends = world.ok(&["depends", "rar"]).stdout;
    let (helper, app) = (depends.find("7zip"), depends.find("rar"));
    assert!(
        helper.is_some() && helper < app,
        "the helper comes first: {depends}"
    );
    assert!(world.ok(&["depends", "inno"]).stdout.contains("innounp"));
}

#[test]
fn downloads_send_cookies_and_use_the_proxy() {
    let world = World::new();
    app(
        &world,
        "c",
        &[("x.txt", b"x")],
        &json!({ "cookie": { "session": "abc", "lang": "en" } }),
    );
    world.set_config(
        "proxy",
        json!(format!("user:secret@{}", world.server.address())),
    );
    world.ok(&["install", "c"]);
    let headers = world.server.headers("/c.zip").join("\n").to_lowercase();
    assert!(
        headers.contains("cookie: lang=en; session=abc"),
        "{headers}"
    );
    assert!(
        headers.contains("proxy-authorization: basic"),
        "went through the proxy: {headers}"
    );

    world.set_config("proxy", json!("default"));
    world.ok(&["uninstall", "c"]);
    world.ok(&["install", "c"]);
}

#[test]
fn server_errors_are_reported() {
    let world = World::new();
    world.manifest(
        "local",
        "e",
        &json!({ "version": "1", "url": world.server.url("/gone.zip"), "hash": "0".repeat(64) }),
    );
    let run = world.fails(&["install", "e"]);
    assert!(run.stderr.contains("404"), "{run}");
    let run = Run::from(
        world
            .command(Path::new(env!("CARGO_BIN_EXE_gelato")), &["install", "e"])
            .env("SCOOP", world.dir.path().join("elsewhere"))
            .output()
            .unwrap(),
    );
    assert!(!run.success, "{run}");
}

#[test]
fn interrupted_downloads_are_retried_and_resumed() {
    let world = World::new();
    let archive = zip(&[("tool.cmd", b"@echo tool\r\n"), ("big.bin", &[7; 4096])]);
    let (url, hash) = world.serve("/flaky.zip", archive);
    world.manifest(
        "local",
        "flaky",
        &json!({ "version": "1", "url": url, "hash": hash, "bin": "tool.cmd" }),
    );
    world.server.fail_next("/flaky.zip", 2);
    let run = world.ok(&["install", "flaky"]);
    assert!(run.stderr.contains("retrying (2/4)"), "{run}");
    assert_eq!(world.server.hits("/flaky.zip"), 3);
    let resumed = world.server.headers("/flaky.zip");
    assert!(
        resumed
            .iter()
            .any(|h| h.to_ascii_lowercase().starts_with("range: bytes=")),
        "{resumed:?}"
    );
    assert_eq!(run_cmd(&world.shims().join("tool.cmd")), "tool");

    // A server that keeps failing is given up on; a 404 isn't retried.
    world.ok(&["uninstall", "flaky"]);
    world.server.fail_next("/flaky.zip", 10);
    let run = world.fails(&["install", "flaky"]);
    assert!(run.stderr.contains("download of"), "{run}");
    assert_eq!(world.server.hits("/flaky.zip"), 3 + 4);
    world.manifest(
        "local",
        "gone",
        &json!({ "version": "1", "url": world.server.url("/gone.zip"), "hash": "0".repeat(64) }),
    );
    world.fails(&["install", "gone"]);
    assert_eq!(world.server.hits("/gone.zip"), 1);
}

#[test]
fn shortcuts_carry_arguments_and_icons() {
    let world = World::new();
    app(
        &world,
        "lnk",
        &[("run.cmd", b"@echo lnk\r\n"), ("app.ico", b"icon")],
        &json!({ "shortcuts": [["run.cmd", "Tools\\Run It", "--fast", "app.ico"]] }),
    );
    world.ok(&["install", "lnk"]);
    let link = world.start_menu().join(r"Tools\Run It.lnk");
    let bytes = std::fs::read(&link).unwrap();
    let utf16 = |s: &str| {
        s.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<u8>>()
    };
    let contains = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    assert!(contains(&utf16("--fast")), "arguments are stored");
    assert!(contains(&utf16("app.ico")), "the icon is stored");
    world.ok(&["uninstall", "lnk"]);
    assert!(!link.exists());
    assert!(
        !link.parent().unwrap().exists(),
        "the emptied subfolder goes too"
    );
}

#[test]
fn cross_extension_shims_replace_stale_files() {
    let world = World::new();
    let exe = std::fs::read(r"C:\Windows\System32\HOSTNAME.EXE").unwrap();
    app(
        &world,
        "a",
        &[("tool.exe", &exe)],
        &json!({ "bin": "tool.exe" }),
    );
    app(
        &world,
        "b",
        &[("tool.cmd", b"@echo from-cmd\r\n")],
        &json!({ "bin": "tool.cmd" }),
    );
    world.ok(&["install", "a"]);
    assert!(world.shims().join("tool.exe").is_file());
    assert!(world.shims().join("tool.shim").is_file());

    // Installing a `.cmd` shim with the same command name removes the stale `.exe`/`.shim`.
    world.ok(&["install", "b"]);
    assert!(!world.shims().join("tool.exe").exists());
    assert!(!world.shims().join("tool.shim").exists());
    assert_eq!(run_cmd(&world.shims().join("tool.cmd")), "from-cmd");

    // Resetting `a` removes the stale `.cmd` and extensionless sh script.
    world.ok(&["reset", "a"]);
    assert!(world.shims().join("tool.exe").is_file());
    assert!(!world.shims().join("tool.cmd").exists());
    assert!(!world.shims().join("tool").exists());
}
