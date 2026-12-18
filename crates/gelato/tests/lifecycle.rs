//! Install, update and uninstall through the real binary, including the failure paths.

mod common;

use common::{World, demo_app, run_cmd, zip};
use serde_json::json;

#[test]
fn install_links_everything_and_uninstall_removes_it_all() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));

    let run = world.ok(&["install", "demo"]);
    assert_eq!(run.stdout, "", "install prints nothing to stdout");
    assert!(run.stderr.contains("Installed 1 app"), "{run}");
    assert!(run.stderr.contains("+ demo 1.0"), "{run}");
    assert!(
        run.stderr.contains("Thanks for installing demo"),
        "notes: {run}"
    );
    assert!(
        run.stderr.contains("suggests installing notepad-plus"),
        "{run}"
    );

    let current = world.current("demo");
    assert!(current.join(r"bin\demo.cmd").is_file());
    assert!(current.join("readme.txt").is_file());
    assert!(
        !current.join("demo-1.0.zip").exists(),
        "archives are deleted after extraction"
    );
    assert!(current.join("scoop-manifest.json").is_file());
    let info: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(current.join("scoop-install.json")).unwrap())
            .unwrap();
    assert_eq!(info["bucket"], "local");
    assert_eq!(World::names(&world.apps().join("demo")), ["current"]);

    // Shim, PATH, environment, shortcut, persist.
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");
    let path = world.path_entries();
    assert!(
        path.contains(&world.shims().display().to_string()),
        "{path:?}"
    );
    assert!(
        path.contains(&current.join("bin").display().to_string()),
        "{path:?}"
    );
    assert_eq!(
        world.env_var("DEMO_HOME").unwrap(),
        current.display().to_string()
    );
    assert!(world.start_menu().join("Demo.lnk").is_file());
    let persisted = world.root.join(r"persist\demo\data\settings.ini");
    assert_eq!(std::fs::read_to_string(&persisted).unwrap(), "default=1");
    assert!(junction::exists(current.join("data")).unwrap());

    let run = world.ok(&["uninstall", "demo"]);
    assert!(run.stderr.contains("- demo 1.0"), "{run}");
    assert!(!world.apps().join("demo").exists());
    assert_eq!(World::names(&world.shims()), Vec::<String>::new());
    assert_eq!(World::names(&world.start_menu()), Vec::<String>::new());
    assert_eq!(world.env_var("DEMO_HOME"), None);
    assert_eq!(world.path_entries(), [world.shims().display().to_string()]);
    assert!(
        World::names(&world.root.join("cache")).is_empty(),
        "downloads go too"
    );
    assert!(persisted.is_file(), "persisted data stays without --purge");

    world.ok(&["install", "demo"]);
    world.ok(&["uninstall", "demo", "--purge"]);
    assert!(!world.root.join(r"persist\demo").exists());
}

#[test]
fn purge_finds_and_removes_leftover_appdata_folders() {
    let world = World::new();
    world.manifest("local", "rclone-ui", &demo_app(&world, "1.0"));
    world.manifest("local", "rclone", &demo_app(&world, "1.0"));
    world.ok(&["install", "rclone-ui", "rclone"]);

    let roaming = world.appdata().join("com.rclone.ui");
    let local = world.local_appdata().join("com.rclone.ui");
    let dot = world.home().join(".rclone-ui");
    let rclone_local = world.local_appdata().join("rclone");
    for dir in [&roaming, &local, &dot, &rclone_local] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("data.txt"), b"payload").unwrap();
    }

    // Non-interactive `--purge` without `--yes` reports leftovers without deleting them.
    let run = world.ok(&["uninstall", "rclone-ui", "--purge"]);
    assert!(run.stderr.contains("com.rclone.ui"), "{run}");
    assert!(run.stderr.contains("--purge --yes"), "{run}");
    assert!(roaming.is_dir());
    assert!(local.is_dir());
    assert!(dot.is_dir());

    // `--purge --yes` removes the leftovers while leaving `rclone`'s AppData alone.
    world.ok(&["install", "rclone-ui"]);
    world.ok(&["uninstall", "rclone-ui", "--purge", "--yes"]);
    assert!(!roaming.exists(), "roaming leftover removed");
    assert!(!local.exists(), "local leftover removed");
    assert!(!dot.exists(), "home dotdir leftover removed");
    assert!(rclone_local.is_dir(), "other installed app's data stays");
}

#[test]
fn update_replaces_in_place_and_keeps_persisted_data() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    world.ok(&["install", "demo"]);
    std::fs::write(world.root.join(r"persist\demo\data\settings.ini"), "mine").unwrap();
    world.ok(&["update", "demo"]);

    world.manifest("local", "demo", &demo_app(&world, "2.0"));
    let run = world.ok(&["update", "demo"]);
    assert!(run.stderr.contains("~ demo 1.0 -> 2.0"), "{run}");
    assert_eq!(World::names(&world.apps().join("demo")), ["current"]);
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 2.0 x");
    let settings = world.current("demo").join(r"data\settings.ini");
    assert_eq!(std::fs::read_to_string(settings).unwrap(), "mine");
    let cache = World::names(&world.root.join("cache"));
    assert_eq!(
        cache.len(),
        2,
        "the new version and the one it replaced stay cached: {cache:?}"
    );
    assert!(cache[0].starts_with("demo#1.0#"));
    assert!(cache[1].starts_with("demo#2.0#"));

    let run = world.ok(&["update", "demo"]);
    assert!(run.stderr.contains("'demo' 2.0 is up to date"), "{run}");
    let run = world.ok(&["update", "*"]);
    assert!(run.stderr.contains("Everything is up to date"), "{run}");
}

/// Batch installs and updates prune each successful app's outdated downloads but leave those of
/// failed apps alone, keeping the replaced version for `rollback`.
#[test]
fn locked_cache_file_warns_without_failing_the_install() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    let cache = world.root.join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let _locked = std::fs::File::options()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(cache.join("demo#0.5#abcdef0.zip"))
        .unwrap();
    let run = world.ok(&["install", "demo"]);
    assert!(
        run.stderr
            .contains("couldn't prune cached downloads for 'demo'"),
        "{run}"
    );
    assert!(run.stderr.contains("Installed 1 app"), "{run}");
}

#[test]
fn a_batch_prunes_only_successful_apps_caches_and_keeps_rollback_files() {
    let world = World::new();
    let simple = |app: &str, version: &str| {
        let archive = zip(&[("version.txt", version.as_bytes())]);
        let (url, hash) = world.serve(&format!("/{app}-{version}.zip"), archive);
        json!({ "version": version, "url": url, "hash": hash })
    };
    let cache = world.root.join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    for app in ["alpha", "beta", "broken"] {
        world.manifest("local", app, &simple(app, "1.0"));
        std::fs::write(cache.join(format!("{app}#0.5#abcdef0.zip")), b"old").unwrap();
    }
    world.ok(&["install", "alpha", "beta", "broken"]);
    let names = World::names(&cache);
    let has = |prefix: &str| names.iter().any(|n| n.starts_with(prefix));
    for app in ["alpha", "beta", "broken"] {
        assert!(has(&format!("{app}#1.0#")), "{app}: {names:?}");
        assert!(!has(&format!("{app}#0.5#")), "{app}: {names:?}");
        std::fs::write(cache.join(format!("{app}#0.9#abcdef0.zip")), b"older").unwrap();
    }
    std::fs::write(cache.join("other#0.1#abcdef0.zip"), b"other").unwrap();

    for app in ["alpha", "beta"] {
        world.manifest("local", app, &simple(app, "2.0"));
    }
    let mut broken = simple("broken", "2.0");
    broken["env_add_path"] = json!("..\\..\\outside");
    world.manifest("local", "broken", &broken);
    let run = world.fails(&["update", "*"]);
    assert!(run.stderr.contains("~ alpha 1.0 -> 2.0"), "{run}");
    assert!(run.stderr.contains("~ beta 1.0 -> 2.0"), "{run}");
    assert!(run.stderr.contains("rolled back to broken 1.0"), "{run}");
    assert!(run.stderr.contains("1 of 3 apps failed"), "{run}");

    let names = World::names(&cache);
    let has = |prefix: &str| names.iter().any(|n| n.starts_with(prefix));
    for app in ["alpha", "beta"] {
        assert!(has(&format!("{app}#1.0#")), "rollback file: {names:?}");
        assert!(has(&format!("{app}#2.0#")), "new file: {names:?}");
        assert!(!has(&format!("{app}#0.9#")), "pruned: {names:?}");
    }
    for prefix in ["broken#0.9#", "broken#1.0#", "broken#2.0#", "other#0.1#"] {
        assert!(has(prefix), "{prefix} kept: {names:?}");
    }

    // The batch kept alpha's replaced download, so rollback still works after an upstream change.
    world
        .server
        .put("/alpha-1.0.zip", b"replaced upstream".to_vec());
    let run = world.ok(&["rollback", "alpha"]);
    assert!(run.stderr.contains("~ alpha 2.0 -> 1.0"), "{run}");
    assert_eq!(
        std::fs::read_to_string(world.current("alpha").join("version.txt")).unwrap(),
        "1.0"
    );
}

#[test]
fn rollback_goes_back_to_the_replaced_version_and_holds_it() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    world.ok(&["install", "demo"]);
    let run = world.fails(&["rollback", "demo"]);
    assert!(run.stderr.contains("no earlier version"), "{run}");

    world.manifest("local", "demo", &demo_app(&world, "2.0"));
    world.ok(&["update", "demo"]);
    std::fs::write(world.root.join(r"persist\demo\data\settings.ini"), "mine").unwrap();
    let info = world.ok(&["info", "demo"]);
    assert!(info.stdout.contains("gelato rollback demo"), "{info}");

    // The old download comes from the cache: the server's copy has changed meanwhile.
    world
        .server
        .put("/demo-1.0.zip", b"replaced upstream".to_vec());
    let run = world.ok(&["rollback", "demo"]);
    assert!(run.stderr.contains("Rolled back 1 app"), "{run}");
    assert!(run.stderr.contains("~ demo 2.0 -> 1.0"), "{run}");
    assert!(run.stderr.contains("held at 1.0"), "{run}");
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");
    let settings = world.current("demo").join(r"data\settings.ini");
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "mine");
    assert_eq!(World::names(&world.apps().join("demo")), ["current"]);

    // Held: `update *` leaves it alone.
    world.ok(&["update", "*"]);
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");

    // A rollback is undone by another one.
    let run = world.ok(&["rollback", "demo"]);
    assert!(run.stderr.contains("~ demo 1.0 -> 2.0"), "{run}");
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 2.0 x");

    // Reinstalling the same version keeps the version to go back to, and so does cleanup.
    world.ok(&["unhold", "demo"]);
    world.ok(&["update", "demo", "--force"]);
    world.ok(&["cleanup", "*", "--cache"]);
    let cache = World::names(&world.root.join("cache"));
    assert!(
        cache.iter().any(|f| f.starts_with("demo#1.0#")),
        "{cache:?}"
    );
    world.ok(&["rollback", "demo"]);
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");

    world.fails(&["rollback", "nope"]);
}

#[test]
fn a_bad_download_changes_nothing() {
    let world = World::new();
    let mut manifest = demo_app(&world, "1.0");
    manifest["hash"] = json!("0".repeat(64));
    world.manifest("local", "demo", &manifest);
    let run = world.fails(&["install", "demo"]);
    assert!(run.stderr.contains("hash check failed"), "{run}");
    assert!(
        run.stderr.contains("hint: bucket 'local' is up to date")
            && run
                .stderr
                .contains("tell the maintainers of bucket 'local'"),
        "the hint says who can fix it: {run}"
    );
    assert!(!world.apps().join("demo").exists());
    let file = world.dir.path().join("demo.json");
    std::fs::write(&file, manifest.to_string()).unwrap();
    let run = world.fails(&["install", &file.display().to_string()]);
    assert!(run.stderr.contains("tell whoever publishes it"), "{run}");
    assert_eq!(
        World::names(&world.root.join("cache")),
        Vec::<String>::new()
    );

    manifest["url"] = json!(world.server.url("/missing.zip"));
    let run = world.fails(&["install", "demo"]);
    assert!(run.stderr.contains("404"), "{run}");

    manifest.as_object_mut().unwrap().remove("hash");
    world.manifest("local", "demo", &manifest);
    let run = world.fails(&["install", "demo"]);
    assert!(run.stderr.contains("--skip-hash-check"), "{run}");
}

/// `update *` updates what it can: an app whose download, hash or dependencies fail is
/// reported, and the command fails at the end.
#[test]
fn one_failed_update_doesnt_stop_the_others() {
    let world = World::new();
    let simple = |app: &str, version: &str| {
        let archive = zip(&[("version.txt", version.as_bytes())]);
        let (url, hash) = world.serve(&format!("/{app}-{version}.zip"), archive);
        json!({ "version": version, "url": url, "hash": hash })
    };
    let apps = ["baddep", "badhash", "good", "missing"];
    for app in apps {
        world.manifest("local", app, &simple(app, "1.0"));
    }
    world.ok(&[&["install"], &apps[..]].concat());

    world.manifest("local", "good", &simple("good", "2.0"));
    let mut missing = simple("missing", "2.0");
    missing["url"] = json!(world.server.url("/gone.zip"));
    world.manifest("local", "missing", &missing);
    let mut badhash = simple("badhash", "2.0");
    badhash["hash"] = json!("sha256:not-a-hash");
    world.manifest("local", "badhash", &badhash);
    let mut baddep = simple("baddep", "2.0");
    baddep["depends"] = json!("nonexistent");
    world.manifest("local", "baddep", &baddep);

    let run = world.fails(&["update", "*"]);
    assert!(run.stderr.contains("can't update 'baddep'"), "{run}");
    assert!(run.stderr.contains("can't update 'badhash'"), "{run}");
    assert!(run.stderr.contains("failed to update 'missing'"), "{run}");
    assert!(run.stderr.contains("404"), "{run}");
    assert!(run.stderr.contains("~ good 1.0 -> 2.0"), "{run}");
    assert!(run.stderr.contains("3 of 4 apps failed"), "{run}");
    let version = |app: &str| std::fs::read_to_string(world.current(app).join("version.txt"));
    assert_eq!(version("good").unwrap(), "2.0");
    for app in ["baddep", "badhash", "missing"] {
        assert_eq!(version(app).unwrap(), "1.0", "{app}");
    }

    // `download` keeps what it could fetch too.
    let run = world.fails(&["download", "missing", "good"]);
    assert!(run.stderr.contains("failed to download 'missing'"), "{run}");
    assert!(run.stdout.contains("good#2.0#"), "{run}");
}

/// Two updates that newly depend on the same missing app install it once.
#[test]
fn updates_share_a_new_dependency() {
    let world = World::new();
    let simple = |app: &str, version: &str| {
        let archive = zip(&[("version.txt", version.as_bytes())]);
        let (url, hash) = world.serve(&format!("/{app}-{version}.zip"), archive);
        json!({ "version": version, "url": url, "hash": hash })
    };
    for app in ["one", "two"] {
        world.manifest("local", app, &simple(app, "1.0"));
    }
    world.ok(&["install", "one", "two"]);

    world.manifest("local", "shared", &simple("shared", "1.0"));
    for app in ["one", "two"] {
        let mut manifest = simple(app, "2.0");
        manifest["depends"] = json!("shared");
        world.manifest("local", app, &manifest);
    }
    let run = world.ok(&["update", "*"]);
    assert_eq!(run.stderr.matches("+ shared").count(), 1, "{run}");
    assert!(run.stderr.contains("Updated 2 apps"), "{run}");
    assert_eq!(world.server.hits("/shared-1.0.zip"), 1);
}

#[test]
fn a_failed_update_rolls_back_to_the_previous_version() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    world.ok(&["install", "demo"]);

    // Fails while linking, after the new version is already in place.
    let mut broken = demo_app(&world, "2.0");
    broken["env_add_path"] = json!("..\\..\\outside");
    world.manifest("local", "demo", &broken);
    let run = world.fails(&["update", "demo"]);
    assert!(run.stderr.contains("rolled back to demo 1.0"), "{run}");
    assert_eq!(World::names(&world.apps().join("demo")), ["current"]);
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");
    assert_eq!(
        world.env_var("DEMO_HOME").unwrap(),
        world.current("demo").display().to_string()
    );
    let run = world.ok(&["list"]);
    assert!(run.stdout.contains("1.0"), "{run}");
}

#[test]
fn a_running_app_is_not_replaced() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    world.ok(&["install", "demo"]);
    let ping = world.current("demo").join("ping.exe");
    std::fs::copy(r"C:\Windows\System32\PING.EXE", &ping).unwrap();
    let mut child = std::process::Command::new(&ping)
        .args(["-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();

    let update = world.run(&["update", "demo", "--force"]);
    let uninstall = world.run(&["uninstall", "demo"]);
    let cleanup = world.run(&["cleanup", "demo"]);
    child.kill().unwrap();
    child.wait().unwrap();

    assert!(
        !update.success && update.stderr.contains("'demo' is running"),
        "{update}"
    );
    assert!(
        update.stderr.contains("ping.exe"),
        "names the process: {update}"
    );
    assert!(
        !uninstall.success && uninstall.stderr.contains("'demo' is running"),
        "{uninstall}"
    );
    assert!(
        cleanup.success,
        "nothing to migrate, so nothing to refuse: {cleanup}"
    );
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");
}

#[test]
fn an_interrupted_swap_is_repaired() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    world.ok(&["install", "demo"]);
    let app = world.apps().join("demo");

    // A leftover staging folder: checkup notices, cleanup removes it.
    std::fs::create_dir(app.join(".new")).unwrap();
    let run = world.ok(&["checkup"]);
    assert!(
        run.stderr.contains("left over from an interrupted install"),
        "{run}"
    );
    world.ok(&["cleanup", "*"]);
    assert_eq!(World::names(&app), ["current"]);

    // Crash between the two renames: `current` gone, `.old` holds the previous version.
    std::fs::rename(app.join("current"), app.join(".old")).unwrap();
    world.ok(&["install", "demo"]);
    assert_eq!(World::names(&app), ["current"]);
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");
}

/// Turns gelato's layout into Scoop's: version folders, `current` a junction to the newest.
fn scoopify(world: &World, app: &str, version: &str, older: &[&str]) {
    let dir = world.apps().join(app);
    std::fs::rename(dir.join("current"), dir.join(version)).unwrap();
    junction::create(dir.join(version), dir.join("current")).unwrap();
    for old in older {
        std::fs::create_dir_all(dir.join(old).join("bin")).unwrap();
    }
}

#[test]
fn apps_installed_by_scoop_are_migrated() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    world.ok(&["install", "demo"]);

    // `cleanup` turns the junction into the real folder and drops old versions.
    scoopify(&world, "demo", "1.0", &["0.9"]);
    let run = world.ok(&["cleanup", "demo"]);
    assert!(run.stderr.contains("Cleaned up 1 app"), "{run}");
    assert_eq!(World::names(&world.apps().join("demo")), ["current"]);
    assert!(!junction::exists(world.current("demo")).unwrap_or(false));
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");

    // So does the next update.
    scoopify(&world, "demo", "1.0", &["0.8"]);
    world.manifest("local", "demo", &demo_app(&world, "2.0"));
    world.ok(&["update", "demo"]);
    assert_eq!(World::names(&world.apps().join("demo")), ["current"]);
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 2.0 x");
}

#[test]
fn archives_and_single_files_are_unpacked() {
    let world = World::new();
    let (url, hash) = world.serve("/tool.zip", zip(&[("tool.cmd", b"@echo tool\r\n")]));
    let (raw_url, raw_hash) = world.serve("/raw.cmd", b"@echo raw\r\n".to_vec());
    world.manifest(
        "local",
        "tool",
        &json!({
            "version": "1",
            "url": [url, format!("{raw_url}#/renamed.cmd")],
            "hash": [hash, raw_hash],
            "bin": ["tool.cmd", ["renamed.cmd", "alias"]],
        }),
    );
    world.ok(&["install", "tool"]);
    assert_eq!(run_cmd(&world.shims().join("tool.cmd")), "tool");
    assert_eq!(run_cmd(&world.shims().join("alias.cmd")), "raw");
}
