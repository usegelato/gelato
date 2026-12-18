//! The read-only and bookkeeping commands, through the real binary.

mod common;

use common::{World, demo_app, run_cmd, zip};
use serde_json::{Value, json};

fn installed_demo() -> World {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    world.ok(&["install", "demo"]);
    world
}

#[test]
fn list_info_and_queries() {
    let world = installed_demo();

    let list = world.ok(&["list"]);
    assert!(
        list.stdout.contains("demo") && list.stdout.contains("1.0"),
        "{list}"
    );
    assert!(list.stdout.contains("local"), "{list}");
    let none = world.ok(&["list", "nothing-matches"]);
    assert!(!none.stdout.contains("demo"), "{none}");

    let info = world.ok(&["info", "demo"]);
    for text in [
        "A demo app",
        "1.0",
        "MIT",
        "https://example.com/demo",
        "Installed",
    ] {
        assert!(info.stdout.contains(text), "missing {text:?}: {info}");
    }

    let cat = world.ok(&["cat", "demo"]);
    let manifest: Value = serde_json::from_str(&cat.stdout).unwrap();
    assert_eq!(manifest["version"], "1.0");

    let prefix = world.ok(&["prefix", "demo"]);
    assert_eq!(
        prefix.stdout.trim(),
        world.current("demo").display().to_string()
    );

    let which = world.ok(&["which", "demo"]);
    assert!(which.stdout.trim().ends_with(r"bin\demo.cmd"), "{which}");
    world.fails(&["which", "nope"]);

    world.fails(&["info", "nope"]);
    world.fails(&["prefix", "nope"]);
    world.fails(&["cat", "../escape"]);
}

#[test]
fn home_refuses_what_isnt_a_web_page() {
    let world = World::new();
    world.manifest(
        "local",
        "bare",
        &json!({ "version": "1", "url": "http://x/a.zip" }),
    );
    world.manifest(
        "local",
        "odd",
        &json!({ "version": "1", "url": "http://x/a.zip", "homepage": "file:///C:/Windows" }),
    );
    assert!(
        world
            .fails(&["home", "bare"])
            .stderr
            .contains("no homepage")
    );
    assert!(
        world
            .fails(&["home", "odd"])
            .stderr
            .contains("not a web address")
    );
}

#[test]
fn search_finds_by_name_and_binary() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    world.manifest(
        "other",
        "unrelated",
        &json!({
            "version": "2",
            "url": "http://x/a.zip",
            "bin": ["bin/rg.exe", ["bin/tool.exe", "my-alias"]]
        }),
    );

    let run = world.ok(&["search", "dem"]);
    assert!(run.stdout.contains("demo"), "{run}");
    assert!(!run.stdout.contains("unrelated"), "{run}");
    // Binary-only matches (both plain and anchored) find the app and report the binary.
    let by_bin = world.ok(&["search", "^rg$"]);
    assert!(
        by_bin.stdout.contains("unrelated") && by_bin.stdout.contains("rg"),
        "{by_bin}"
    );
    let by_alias = world.ok(&["search", "my-alias"]);
    assert!(
        by_alias.stdout.contains("unrelated") && by_alias.stdout.contains("my-alias"),
        "{by_alias}"
    );
    let all = world.ok(&["search"]);
    assert!(
        all.stdout.contains("demo") && all.stdout.contains("unrelated"),
        "{all}"
    );
    world.ok(&["search", "^unrel"]);
    let none = world.run(&["search", "zzz-nothing"]);
    assert!(
        none.stderr.contains("No matches") || !none.success,
        "{none}"
    );
}

#[test]
fn hold_blocks_updates_until_unhold() {
    let world = installed_demo();
    world.ok(&["hold", "demo"]);
    world.manifest("local", "demo", &demo_app(&world, "2.0"));

    let status = world.ok(&["status", "--local"]);
    assert!(status.stdout.contains("2.0"), "{status}");
    assert!(status.stdout.to_lowercase().contains("held"), "{status}");

    let run = world.ok(&["update", "demo"]);
    assert!(run.stderr.contains("held"), "{run}");
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");

    world.ok(&["unhold", "demo"]);
    world.ok(&["update", "*"]);
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 2.0 x");
    world.fails(&["hold", "nope"]);
}

/// `--json` prints what the tables show, for scripts.
#[test]
fn json_output_for_scripts() {
    let world = installed_demo();
    let parse = |args: &[&str]| -> serde_json::Value {
        let run = world.ok(args);
        serde_json::from_str(&run.stdout).unwrap_or_else(|e| panic!("{e}: {run}"))
    };

    let list = parse(&["list", "--json"]);
    assert_eq!(list[0]["name"], "demo");
    assert_eq!(list[0]["version"], "1.0");
    assert_eq!(list[0]["source"], "local");
    assert_eq!(list[0]["held"], false);
    assert_eq!(list[0]["dependency"], false);
    assert!(list[0]["updated"].as_str().unwrap().ends_with('Z'));
    assert_eq!(parse(&["list", "nothing", "--json"]), json!([]));

    assert_eq!(parse(&["status", "--local", "--json"]), json!([]));
    let mut manifest = demo_app(&world, "2.0");
    manifest["checkver"] = json!({ "github": "https://github.com/example/demo" });
    world.manifest("local", "demo", &manifest);
    let status = parse(&["status", "--local", "--json"]);
    assert_eq!(
        status,
        json!([{
            "name": "demo",
            "installed": "1.0",
            "latest": "2.0",
            "outdated": true,
            "missing_dependencies": [],
            "held": false,
            "release_notes": "https://github.com/example/demo/releases",
        }])
    );

    let info = parse(&["info", "demo", "--json"]);
    assert_eq!(info["name"], "demo");
    assert_eq!(info["version"], "2.0");
    assert_eq!(info["installed"]["version"], "1.0");
    assert!(
        info["binaries"]
            .as_array()
            .unwrap()
            .contains(&json!("demo")),
        "{info}"
    );
    assert_eq!(info["downloads"].as_array().unwrap().len(), 1);

    let search = parse(&["search", "dem", "--json"]);
    assert_eq!(search[0]["name"], "demo");
    assert_eq!(search[0]["version"], "2.0");
    assert_eq!(search[0]["bucket"], "local");
    assert_eq!(search[0]["bucket_added"], true);

    let which = parse(&["which", "demo", "--json"]);
    assert_eq!(which["command"], "demo");
    assert!(
        which["path"].as_str().unwrap().contains(r"apps\demo"),
        "{which}"
    );
    assert!(which["shim"].as_str().unwrap().contains("shims"), "{which}");
}

#[test]
fn status_only_links_release_notes_for_outdated_apps() {
    let world = installed_demo();
    let mut current = demo_app(&world, "1.0");
    current["checkver"] = json!({ "github": "https://github.com/example/demo" });
    world.manifest("local", "demo", &current);
    world.ok(&["hold", "demo"]);

    let parse = || -> Value {
        serde_json::from_str(&world.ok(&["status", "--local", "--json"]).stdout).unwrap()
    };
    assert_eq!(
        parse(),
        json!([{
            "name": "demo",
            "installed": "1.0",
            "latest": "1.0",
            "outdated": false,
            "missing_dependencies": [],
            "held": true,
            "release_notes": null,
        }])
    );

    let mut next = demo_app(&world, "2.0");
    next["checkver"] = json!({ "github": "https://github.com/example/demo" });
    world.manifest("local", "demo", &next);
    assert_eq!(
        parse(),
        json!([{
            "name": "demo",
            "installed": "1.0",
            "latest": "2.0",
            "outdated": true,
            "missing_dependencies": [],
            "held": true,
            "release_notes": "https://github.com/example/demo/releases",
        }])
    );
}

#[test]
fn status_links_to_the_release_notes() {
    let world = installed_demo();
    let mut manifest = demo_app(&world, "2.0");
    manifest["checkver"] = json!({ "github": "https://github.com/example/demo" });
    world.manifest("local", "demo", &manifest);
    let status = world.ok(&["status", "--local"]);
    let header = status.stdout.lines().next().unwrap();
    let row = status.stdout.lines().nth(1).unwrap();
    assert!(header.ends_with("Release notes"), "{status}");
    assert!(
        row.ends_with("https://github.com/example/demo/releases"),
        "{status}"
    );
    assert_eq!(
        header.find("Release notes"),
        row.find("https://"),
        "aligned: {status}"
    );

    // Without one, no column.
    world.manifest("local", "demo", &demo_app(&world, "2.0"));
    let status = world.ok(&["status", "--local"]);
    assert!(!status.stdout.contains("Release notes"), "{status}");
}

#[test]
fn dependencies_install_first() {
    let world = World::new();
    let (url, hash) = world.serve("/lib.zip", zip(&[("lib.txt", b"lib")]));
    world.manifest(
        "local",
        "lib",
        &json!({ "version": "1", "url": url, "hash": hash }),
    );
    let (url, hash) = world.serve("/top.zip", zip(&[("top.txt", b"top")]));
    world.manifest(
        "local",
        "top",
        &json!({ "version": "1", "url": url, "hash": hash, "depends": "lib" }),
    );
    world.manifest(
        "local",
        "loop-a",
        &json!({ "version": "1", "url": "http://x/a.zip", "depends": "loop-b" }),
    );
    world.manifest(
        "local",
        "loop-b",
        &json!({ "version": "1", "url": "http://x/b.zip", "depends": "loop-a" }),
    );

    let depends = world.ok(&["depends", "top"]);
    let order: Vec<&str> = depends.stdout.split_whitespace().collect();
    let (lib, top) = (
        order.iter().position(|s| s.contains("lib")),
        order.iter().position(|s| s.contains("top")),
    );
    assert!(lib < top && lib.is_some(), "{depends}");

    assert!(
        world
            .fails(&["install", "loop-a"])
            .stderr
            .contains("ircular")
    );

    world.ok(&["install", "top", "--independent"]);
    assert!(!world.apps().join("lib").exists());
    world.ok(&["uninstall", "top"]);
    world.ok(&["install", "top"]);
    assert!(world.current("lib").join("lib.txt").is_file());
}

/// Apps installed only as dependencies go when the last app that needs them goes, with
/// `uninstall`, or with `cleanup *` when an update stopped needing them.
#[test]
fn dependencies_go_when_nothing_needs_them_anymore() {
    let world = World::new();
    let simple = |app: &str, depends: &[&str]| {
        let (url, hash) = world.serve(&format!("/{app}.zip"), zip(&[("x.txt", app.as_bytes())]));
        world.manifest(
            "local",
            app,
            &json!({ "version": "1", "url": url, "hash": hash, "depends": depends }),
        );
    };
    simple("base", &[]);
    simple("lib", &["base"]);
    simple("one", &["local/lib"]);
    simple("two", &["lib"]);
    world.ok(&["install", "one", "two"]);
    let list = world.ok(&["list"]).stdout;
    let lib_line = list.lines().find(|l| l.starts_with("lib")).unwrap();
    assert!(lib_line.contains("Dependency"), "{list}");

    let run = world.ok(&["uninstall", "lib"]);
    assert!(
        run.stderr.contains("'lib' is needed by 'one', 'two'"),
        "{run}"
    );
    world.ok(&["install", "lib"]);
    assert!(
        !world
            .ok(&["list"])
            .stdout
            .lines()
            .any(|l| l.starts_with("lib") && l.contains("Dependency"))
    );
    world.ok(&["uninstall", "lib"]);
    world.ok(&["uninstall", "one", "two"]);
    assert!(!world.apps().join("base").exists(), "base went with lib");

    // Needed by another app: it stays until that one goes, then takes its own along.
    world.ok(&["install", "one", "two"]);
    let run = world.ok(&["uninstall", "one"]);
    assert!(!run.stderr.contains("- lib"), "{run}");
    let run = world.ok(&["uninstall", "two"]);
    assert!(
        run.stderr.contains("- lib") && run.stderr.contains("- base"),
        "{run}"
    );
    assert!(run.stderr.contains("Uninstalled 3 apps"), "{run}");

    // Asked for by name: it stays.
    world.ok(&["install", "one"]);
    let run = world.ok(&["install", "lib"]);
    assert!(
        run.stderr.contains("now stays until you uninstall it"),
        "{run}"
    );
    let run = world.ok(&["uninstall", "one"]);
    assert!(!run.stderr.contains("- lib"), "{run}");
    world.ok(&["uninstall", "lib"]);

    // An update that drops a dependency leaves it for `cleanup *`.
    world.ok(&["install", "two"]);
    let (url, hash) = world.serve("/two2.zip", zip(&[("x.txt", b"two 2")]));
    world.manifest(
        "local",
        "two",
        &json!({ "version": "2", "url": url, "hash": hash }),
    );
    world.ok(&["update", "two"]);
    assert!(world.current("lib").is_dir());
    let run = world.ok(&["cleanup", "*"]);
    assert!(
        run.stderr
            .contains("Uninstalled 2 dependencies nothing needs anymore"),
        "{run}"
    );
    assert!(!world.apps().join("lib").exists());
    assert!(world.current("two").is_dir());
}

#[test]
fn config_reads_writes_and_removes() {
    let world = World::new();
    world.ok(&["config", "use_lessmsi", "true"]);
    assert_eq!(world.config()["use_lessmsi"], json!(true));
    assert_eq!(world.ok(&["config", "use_lessmsi"]).stdout.trim(), "true");
    world.ok(&["config", "aria2-enabled", "some text"]);
    assert_eq!(world.config()["aria2-enabled"], "some text");
    let all = world.ok(&["config"]);
    assert!(all.stdout.contains("use_lessmsi"), "{all}");
    world.ok(&["config", "rm", "use_lessmsi"]);
    assert!(world.config().get("use_lessmsi").is_none());
    let missing = world.run(&["config", "use_lessmsi"]);
    assert!(missing.stdout.trim().is_empty(), "{missing}");
}

#[test]
fn auto_refresh_sets_when_install_updates_first() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    world.set_config("last_update", json!("2020-01-01T00:00:00Z"));
    world.ok(&["config", "auto_refresh", "false"]);
    world.ok(&["install", "demo"]);
    assert_eq!(world.server.hits("/release.json"), 0, "no refresh");

    let run = world.fails(&["config", "auto_refresh", "soon"]);
    assert!(run.stderr.contains("number of hours"), "{run}");
    world.ok(&["config", "auto_refresh", "48"]);
    world.ok(&["uninstall", "demo"]);
    world.ok(&["install", "demo"]);
    assert_eq!(
        world.server.hits("/release.json"),
        1,
        "stale after 48 hours"
    );
    world.ok(&["uninstall", "demo"]);
    world.ok(&["install", "demo"]);
    assert_eq!(world.server.hits("/release.json"), 1, "fresh now");
}

/// `auto_update` registers a task (here with a stand-in for schtasks.exe) that runs a hidden
/// launcher, which updates every app that isn't held.
#[test]
fn auto_update_schedules_updates_of_all_apps() {
    let world = installed_demo();
    let fake = world.dir.path().join("schtasks.cmd");
    let log = world.dir.path().join("schtasks.log");
    let xml = world.dir.path().join("task.xml");
    std::fs::write(
        &fake,
        format!(
            "@echo %* >> \"{}\"\r\n@if /i \"%1\"==\"/Create\" copy /y \"%~5\" \"{}\" >nul\r\n",
            log.display(),
            xml.display()
        ),
    )
    .unwrap();
    common::ensure_shim_launcher();
    let gelato = |args: &[&str]| {
        common::Run::from(
            world
                .command(std::path::Path::new(env!("CARGO_BIN_EXE_gelato")), args)
                .env("GELATO_TEST_SCHTASKS", &fake)
                .output()
                .unwrap(),
        )
    };

    let run = gelato(&["config", "auto_update", "daily"]);
    assert!(run.success, "{run}");
    assert!(run.stderr.contains("every day"), "{run}");
    assert!(
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("/Create /TN \"gelato auto-update\"")
    );
    let bytes = std::fs::read(&xml).unwrap();
    let units: Vec<u16> = bytes[2..]
        .chunks(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let task = String::from_utf16(&units).unwrap();
    let launcher = world.apps().join(r"gelato\auto-update.exe");
    assert!(task.contains(&launcher.display().to_string()), "{task}");
    assert!(task.contains("<DaysInterval>1</DaysInterval>"), "{task}");
    assert_eq!(world.config()["auto_update"], "daily");
    let shim = std::fs::read_to_string(launcher.with_extension("shim")).unwrap();
    assert!(shim.contains("update --all --scheduled"), "{shim}");
    assert!(!gelato(&["config", "auto_update", "hourly"]).success);

    // What the task runs: gelato and the buckets are refreshed even with `auto_refresh` off,
    // then every app is updated.
    world.ok(&["config", "auto_refresh", "false"]);
    world.manifest("local", "demo", &demo_app(&world, "2.0"));
    let hits = world.server.hits("/release.json");
    let status = world.command(&launcher, &[]).status().unwrap();
    assert!(status.success());
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 2.0 x");
    assert_eq!(world.server.hits("/release.json"), hits + 1);
    let audit_log = world.apps().join(r"gelato\auto-update.log");
    let logged = std::fs::read_to_string(&audit_log).unwrap();
    assert!(
        logged.contains("=== ") && logged.contains("demo"),
        "{logged}"
    );

    // A scheduled run that records an error is surfaced by `checkup`.
    std::fs::write(
        &audit_log,
        "=== 2026-12-11 12:00:00 ===\nerror: simulated failure\n",
    )
    .unwrap();
    let checkup = world.ok(&["checkup"]);
    assert!(checkup.stderr.contains("auto-update.log"), "{checkup}");

    let run = gelato(&["config", "auto_update", "weekly"]);
    assert!(run.success, "{run}");
    let weekly: Vec<u16> = std::fs::read(&xml).unwrap()[2..]
        .chunks(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert!(
        String::from_utf16(&weekly)
            .unwrap()
            .contains("<DaysInterval>7</DaysInterval>")
    );
    let run = gelato(&["config", "auto_update", "off"]);
    assert!(run.success, "{run}");
    assert!(
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("/Delete /TN \"gelato auto-update\"")
    );
    assert!(!launcher.exists());
    assert!(world.config().get("auto_update").is_none());
    assert!(gelato(&["config", "auto_update", "daily"]).success);
    assert!(gelato(&["config", "rm", "auto_update"]).success);
    assert!(!launcher.exists());
}

#[test]
fn cache_show_and_rm() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    world.ok(&["download", "demo"]);
    assert!(
        !world.apps().join("demo").exists(),
        "download doesn't install"
    );
    let show = world.ok(&["cache"]);
    assert!(
        show.stdout.contains("demo") || show.stderr.contains("demo"),
        "{show}"
    );
    world.ok(&["cache", "show", "demo"]);

    // A cached download is used: the server isn't asked again.
    let hits = world.server.hits("/demo-1.0.zip");
    world.ok(&["install", "demo"]);
    assert_eq!(world.server.hits("/demo-1.0.zip"), hits);
    world.ok(&["download", "demo", "--force"]);
    assert_eq!(world.server.hits("/demo-1.0.zip"), hits + 1);
    // The same file asked for twice is fetched once.
    let run = world.ok(&["download", "demo", "demo", "--force"]);
    assert_eq!(world.server.hits("/demo-1.0.zip"), hits + 2);
    assert_eq!(run.stdout.lines().count(), 2, "{run}");

    world.ok(&["cache", "rm", "demo"]);
    assert_eq!(
        World::names(&world.root.join("cache")),
        Vec::<String>::new()
    );
    world.ok(&["download", "demo"]);
    world.ok(&["cache", "rm", "*"]);
    assert_eq!(
        World::names(&world.root.join("cache")),
        Vec::<String>::new()
    );
}

#[test]
fn shims_can_be_added_inspected_and_removed() {
    let world = installed_demo();
    let target = world.current("demo").join(r"bin\demo.cmd");
    world.ok(&[
        "shim",
        "add",
        "greet",
        &target.display().to_string(),
        "--",
        "hello",
    ]);
    assert_eq!(
        run_cmd(&world.shims().join("greet.cmd")),
        "demo 1.0 hello x"
    );

    let list = world.ok(&["shim", "list"]);
    assert!(
        list.stdout.contains("greet") && list.stdout.contains("demo"),
        "{list}"
    );
    let filtered = world.ok(&["shim", "list", "^gr"]);
    assert!(
        filtered.stdout.contains("greet")
            && !filtered.stdout.lines().any(|l| l.starts_with("demo")),
        "{filtered}"
    );
    let info = world.ok(&["shim", "info", "greet"]);
    assert!(info.stdout.contains("demo.cmd"), "{info}");
    world.fails(&["shim", "info", "nope"]);
    world.fails(&["shim", "list", "("]);

    world.ok(&["shim", "rm", "greet"]);
    assert!(!world.shims().join("greet.cmd").exists());
    world.fails(&["shim", "add", "bad", r"C:\does\not\exist.exe"]);
}

#[test]
fn shim_alter_switches_between_providers() {
    let world = World::new();
    for (app, text) in [("one", "first"), ("two", "second")] {
        let script = format!("@echo {text}\r\n");
        let (url, hash) = world.serve(
            &format!("/{app}.zip"),
            zip(&[("tool.cmd", script.as_bytes())]),
        );
        world.manifest(
            "local",
            app,
            &json!({ "version": "1", "url": url, "hash": hash, "bin": "tool.cmd" }),
        );
        world.ok(&["install", app]);
    }
    assert_eq!(run_cmd(&world.shims().join("tool.cmd")), "second");
    world.ok(&["shim", "alter", "tool"]);
    assert_eq!(run_cmd(&world.shims().join("tool.cmd")), "first");

    // Uninstalling the app the shim points to hands it back to the other one.
    world.ok(&["uninstall", "one"]);
    assert_eq!(run_cmd(&world.shims().join("tool.cmd")), "second");
}

#[test]
fn reset_recreates_links() {
    let world = installed_demo();
    std::fs::remove_file(world.shims().join("demo.cmd")).unwrap();
    std::fs::remove_dir_all(world.start_menu()).unwrap();
    world.ok(&["reset", "demo"]);
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");
    assert!(world.start_menu().join("Demo.lnk").is_file());
    world.ok(&["reset", "*"]);
    world.fails(&["reset", "nope"]);
}

#[test]
fn export_and_import_round_trip() {
    let world = installed_demo();
    world.ok(&["hold", "demo"]);
    let export = world.ok(&["export"]);
    let scoopfile: Value = serde_json::from_str(&export.stdout).unwrap();
    assert_eq!(scoopfile["apps"][0]["Name"], "demo");
    assert_eq!(scoopfile["apps"][0]["Source"], "local");
    assert!(
        scoopfile["apps"][0]["Info"]
            .as_str()
            .unwrap_or_default()
            .contains("Held")
    );
    let with_config: Value =
        serde_json::from_str(&world.ok(&["export", "--config"]).stdout).unwrap();
    assert!(with_config["config"].is_object());

    world.ok(&["unhold", "demo"]);
    world.ok(&["uninstall", "demo"]);
    let file = world.dir.path().join("scoopfile.json");
    std::fs::write(&file, &export.stdout).unwrap();
    world.ok(&["import", &file.display().to_string()]);
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");
    assert!(world.ok(&["list"]).stdout.to_lowercase().contains("held"));

    std::fs::write(&file, "not json").unwrap();
    world.fails(&["import", &file.display().to_string()]);
}

#[test]
fn checkup_and_status_report_problems() {
    let world = installed_demo();
    world.ok(&["checkup"]);

    // A broken install: the receipt is gone.
    std::fs::remove_file(world.current("demo").join("scoop-install.json")).unwrap();
    let status = world.run(&["status", "--local"]);
    assert!(status.success, "{status}");
    world.ok(&["checkup"]);
}

#[test]
fn install_from_a_manifest_path_or_url() {
    let world = World::new();
    let manifest = demo_app(&world, "1.0");
    let file = world.dir.path().join("demo.json");
    std::fs::write(&file, manifest.to_string()).unwrap();
    world.ok(&["install", &file.display().to_string()]);
    assert_eq!(run_cmd(&world.shims().join("demo.cmd")), "demo 1.0 x");
    world.ok(&["uninstall", "demo"]);

    world
        .server
        .put("/manifests/demo.json", manifest.to_string().into_bytes());
    world.ok(&["install", &world.server.url("/manifests/demo.json")]);
    let run = world.ok(&["update", "demo", "--force"]);
    assert!(run.stderr.contains("demo"), "{run}");
    world.fails(&["install", &world.server.url("/manifests/missing.json")]);
    assert!(
        world
            .fails(&["install", "demo@0.9"])
            .stderr
            .contains("specific version")
    );
}

#[test]
fn architecture_specific_downloads() {
    let world = World::new();
    world.manifest("local", "arch", &two_arch_app(&world));
    world.ok(&["install", "arch", "--arch", "32bit"]);
    assert_eq!(run_cmd(&world.shims().join("arch.cmd")), "32bit");
    assert!(
        world
            .fails(&["install", "arch-none", "--arch", "arm64"])
            .stderr
            .contains("arch-none")
    );
    world.manifest(
        "local",
        "only64",
        &json!({ "version": "1", "architecture": { "64bit": { "url": "http://x/a.zip" } } }),
    );
    world.fails(&["install", "only64", "--arch", "32bit"]);
}

#[test]
fn quiet_and_verbose_output() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    let quiet = world.ok(&["install", "demo", "--quiet"]);
    assert!(quiet.stderr.is_empty(), "{quiet}");
    let verbose = world.ok(&["update", "demo", "--force", "--no-cache", "--verbose"]);
    assert!(
        verbose.stderr.contains("http://127.0.0.1"),
        "verbose shows URLs: {verbose}"
    );
    world.fails(&["list", "--quiet", "--verbose"]);
}

#[test]
fn update_without_arguments_checks_gelato_and_buckets() {
    let world = installed_demo();
    let run = world.ok(&["update"]);
    assert!(world.server.hits("/release.json") >= 1, "{run}");

    // A missing release is not an error.
    world.set_config(
        "self_update_url",
        json!(world.server.url("/no-release.json")),
    );
    world.ok(&["update"]);
    world.ok(&["status"]);
}

#[test]
fn setup_installs_gelato_and_shims_it() {
    let world = World::new();
    // A bucket exists, so setup doesn't add (clone) the main bucket.
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    let bin = world.dir.path().join("unpacked");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("gelato.exe");
    let shim = common::ensure_shim_launcher();
    std::fs::copy(env!("CARGO_BIN_EXE_gelato"), &exe).unwrap();
    // Missing launchers fail with a clear error.
    let missing = common::Run::from(world.command(&exe, &["setup"]).output().unwrap());
    assert!(
        !missing.success && missing.stderr.contains("gelato-shim.exe"),
        "{missing}"
    );
    std::fs::copy(shim, bin.join("gelato-shim.exe")).unwrap();
    std::fs::copy(
        shim.with_file_name("gelato-shim-gui.exe"),
        bin.join("gelato-shim-gui.exe"),
    )
    .unwrap();
    for _ in 0..2 {
        // Running it again repairs and changes nothing.
        let run = common::Run::from(world.command(&exe, &["setup"]).output().unwrap());
        assert!(run.success, "{run}");
        assert_eq!(world.path_entries(), [world.shims().display().to_string()]);
    }
    assert!(world.current("gelato").join("gelato.exe").is_file());
    let version = std::process::Command::new(world.shims().join("gelato.exe"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&version.stdout).contains(env!("CARGO_PKG_VERSION")));
    assert_eq!(World::names(&world.root.join("buckets")), ["local"]);
}

#[test]
fn exe_commands_get_a_launcher_shim() {
    let world = World::new();
    let hostname = std::fs::read(r"C:\Windows\System32\HOSTNAME.EXE").unwrap();
    let (url, hash) = world.serve("/hn.zip", zip(&[("bin/hn.exe", &hostname)]));
    world.manifest(
        "local",
        "hn",
        &json!({ "version": "1", "url": url, "hash": hash, "bin": [["bin\\hn.exe", "hn"], ["bin\\hn.exe", "hn-args", "--bad-flag"]] }),
    );
    world.ok(&["install", "hn"]);
    let shim = world.shims().join("hn.exe");
    assert!(world.shims().join("hn.shim").is_file());
    let expected = std::process::Command::new("hostname.exe")
        .output()
        .unwrap()
        .stdout;
    let output = std::process::Command::new(&shim).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, expected);
    let with_args = std::process::Command::new(world.shims().join("hn-args.exe"))
        .output()
        .unwrap();
    assert!(
        !with_args.status.success(),
        "the shim passes its args (hostname rejects them)"
    );

    let which = world.ok(&["which", "hn"]);
    assert!(which.stdout.trim().ends_with(r"bin\hn.exe"), "{which}");
    world.ok(&["uninstall", "hn"]);
    assert_eq!(World::names(&world.shims()), Vec::<String>::new());
}

#[test]
fn cleanup_handles_caches_and_failures() {
    use std::os::windows::fs::OpenOptionsExt;

    let world = installed_demo();
    world.fails(&["cleanup"]);

    // An outdated download goes with --cache; the current one stays.
    let cache = world.root.join("cache");
    std::fs::write(cache.join("demo#0.9#abcdef0.zip"), vec![0; 2048]).unwrap();
    let run = world.ok(&["cleanup", "demo", "--cache"]);
    assert!(run.stderr.contains("Freed 2.0 KB"), "{run}");
    assert_eq!(World::names(&cache).len(), 1);

    // An old Scoop version folder with a file held open can't go yet: a warning, and the next
    // cleanup retries. Nothing is broken meanwhile.
    let old = world.apps().join(r"demo\0.9");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("locked.txt"), "x").unwrap();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(old.join("locked.txt"))
        .unwrap();
    let run = world.ok(&["cleanup", "--all"]);
    drop(file);
    assert!(run.stderr.contains("couldn't remove"), "{run}");
    assert!(world.apps().join(r"demo\0.9").exists());
    world.ok(&["cleanup", "--all"]);
    assert_eq!(World::names(&world.apps().join("demo")), ["current"]);
}

#[test]
fn reset_reports_apps_it_cant_relink() {
    let world = installed_demo();
    std::fs::remove_file(world.current("demo").join(r"bin\demo.cmd")).unwrap();
    let run = world.fails(&["reset", "demo"]);
    assert!(run.stderr.contains("failed to reset 'demo'"), "{run}");
}

#[test]
fn setup_run_from_the_installed_copy_only_repairs() {
    let world = World::new();
    world.manifest("local", "demo", &demo_app(&world, "1.0"));
    let bin = world.dir.path().join("unpacked");
    std::fs::create_dir_all(&bin).unwrap();
    let shim = common::ensure_shim_launcher();
    std::fs::copy(env!("CARGO_BIN_EXE_gelato"), bin.join("gelato.exe")).unwrap();
    std::fs::copy(shim, bin.join("gelato-shim.exe")).unwrap();
    std::fs::copy(
        shim.with_file_name("gelato-shim-gui.exe"),
        bin.join("gelato-shim-gui.exe"),
    )
    .unwrap();
    let setup = |exe: &std::path::Path| {
        let run = common::Run::from(world.command(exe, &["setup"]).output().unwrap());
        assert!(run.success, "{run}");
    };
    setup(&bin.join("gelato.exe"));
    // Lost PATH entry; running `gelato setup` even through the running shim succeeds.
    world.set_env_var("PATH", "");
    setup(&world.shims().join("gelato.exe"));
    assert_eq!(world.path_entries(), [world.shims().display().to_string()]);
}

/// A manifest with 32- and 64-bit downloads; each command prints its architecture.
fn two_arch_app(world: &World) -> Value {
    let (url64, hash64) = world.serve("/a64.zip", zip(&[("arch.cmd", b"@echo 64bit\r\n")]));
    let (url32, hash32) = world.serve("/a32.zip", zip(&[("arch.cmd", b"@echo 32bit\r\n")]));
    json!({
        "version": "1",
        "bin": "arch.cmd",
        "architecture": {
            "64bit": { "url": url64, "hash": hash64 },
            "32bit": { "url": url32, "hash": hash32 }
        }
    })
}

#[test]
fn scoopfiles_carry_architecture_and_settings_but_not_credentials() {
    let old = World::new();
    let manifest = two_arch_app(&old);
    old.manifest("local", "arch", &manifest);
    // 32-bit differs from the machine on x64 and ARM64 alike, so it is recorded.
    old.ok(&["install", "arch", "--arch", "32bit"]);
    old.ok(&["config", "use_lessmsi", "true"]);
    old.set_config("gh_token", json!("secret"));
    let export = old.ok(&["export", "--config"]).stdout;
    let mut scoopfile: Value = serde_json::from_str(&export).unwrap();
    assert_eq!(scoopfile["apps"][0]["Info"], "32bit");
    assert!(
        scoopfile["config"].get("gh_token").is_none(),
        "credentials stay home"
    );
    assert!(scoopfile["config"].get("proxy").is_none());

    // A new machine imports it from a URL; an app that can't be found fails on its own.
    scoopfile["apps"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "Name": "missing", "Source": "local" }));
    let new = World::new();
    new.manifest("local", "arch", &manifest);
    new.server
        .put("/scoopfile.json", scoopfile.to_string().into_bytes());
    let run = new.fails(&["import", &new.server.url("/scoopfile.json")]);
    assert!(run.stderr.contains("couldn't import 'missing'"), "{run}");
    assert!(run.stderr.contains("1 of 2 apps"), "{run}");
    assert_eq!(run_cmd(&new.shims().join("arch.cmd")), "32bit");
    assert_eq!(new.config()["use_lessmsi"], json!(true));
    assert_eq!(
        new.config()["proxy"],
        "none",
        "local settings not in the file stay"
    );
}

#[test]
fn export_and_import_preserve_dependencies_and_reload_trusted_buckets() {
    let old = World::new();
    old.set_config("trusted_buckets", json!(["local"]));
    let (dep_url, dep_hash) = old.serve("/dep.zip", zip(&[("dep.txt", b"d")]));
    let (top_url, top_hash) = old.serve("/top.zip", zip(&[("top.txt", b"t")]));
    let dep = json!({ "version": "1", "url": dep_url, "hash": dep_hash });
    let top = json!({
        "version": "1",
        "url": top_url,
        "hash": top_hash,
        "depends": ["dep"],
        "post_install": "Set-Content \"$dir\\ran.txt\" ok"
    });
    old.manifest("local", "dep", &dep);
    old.manifest("local", "top", &top);
    old.ok(&["install", "top"]);

    let exported = old.ok(&["export", "--config"]).stdout;
    let file = old.dir.path().join("scoopfile.json");
    std::fs::write(&file, &exported).unwrap();

    let new = World::new();
    new.manifest("local", "dep", &dep);
    new.manifest("local", "top", &top);
    // `local` isn't trusted in `new` yet; `import` must reload the imported `trusted_buckets`.
    new.ok(&["import", &file.display().to_string()]);
    assert!(new.current("top").join("ran.txt").is_file());
    // `dep` stayed marked as a dependency, so uninstalling `top` removes it too.
    new.ok(&["uninstall", "top"]);
    assert!(!new.apps().join("dep").exists());
}

#[test]
fn completions_generates_shell_scripts() {
    let world = World::new();
    let ps = world.ok(&["completions", "powershell"]);
    assert!(ps.stdout.contains("Register-ArgumentCompleter"), "{ps}");
    let bash = world.ok(&["completions", "bash"]);
    assert!(bash.stdout.contains("_gelato"), "{bash}");
}
