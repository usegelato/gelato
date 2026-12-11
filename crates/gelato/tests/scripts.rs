//! Manifest scripts and installers: trust, Scoop's variables, failures and rollback.
//! These start PowerShell, so they are slower than the rest.

mod common;

use common::{World, zip};
use serde_json::{Value, json};

fn app_with_scripts(world: &World, version: &str, extra: &Value) -> Value {
    let (url, hash) = world.serve(
        &format!("/s-{version}.zip"),
        zip(&[("payload.txt", version.as_bytes())]),
    );
    let mut manifest = json!({ "version": version, "url": url, "hash": hash });
    for (key, value) in extra.as_object().unwrap() {
        manifest[key] = value.clone();
    }
    manifest
}

#[test]
fn scripts_from_untrusted_buckets_need_approval() {
    let world = World::new();
    let manifest = app_with_scripts(
        &world,
        "1",
        &json!({ "post_install": "Set-Content \"$dir\\ran.txt\" yes" }),
    );
    world.manifest("local", "s", &manifest);

    let run = world.fails(&["install", "s"]);
    assert!(run.stderr.contains("runs PowerShell scripts"), "{run}");
    assert!(
        run.stderr.contains("Set-Content"),
        "shows the script: {run}"
    );
    assert!(run.stderr.contains("without a terminal"), "{run}");
    assert!(!world.apps().join("s").exists());

    world.set_config("trusted_buckets", json!(["local"]));
    world.ok(&["install", "s"]);
    assert!(world.current("s").join("ran.txt").is_file());

    // The comma-separated form `gelato config trusted_buckets a,b` writes works too.
    world.ok(&["config", "trusted_buckets", "other,local"]);
    world.ok(&["uninstall", "s"]);
}

#[test]
fn scripts_see_scoops_variables_and_helpers() {
    let world = World::new();
    world.set_config("trusted_buckets", json!(["local"]));
    let script = [
        "$values = @($app, $version, $architecture, $bucket, $cmd, $fname, $manifest.version, (appdir $app), $persist_dir, $global)",
        "Set-Content \"$dir\\vars.txt\" ($values -join '|')",
        "info 'just saying'",
        "warn 'careful now'",
    ];
    let manifest = app_with_scripts(&world, "1", &json!({ "post_install": script }));
    world.manifest("local", "s", &manifest);
    let run = world.ok(&["install", "s"]);
    assert!(
        run.stderr.contains("careful now"),
        "warnings always show: {run}"
    );
    assert!(
        !run.stderr.contains("just saying"),
        "other output only with --verbose: {run}"
    );

    let vars = std::fs::read_to_string(world.current("s").join("vars.txt")).unwrap();
    let persist = world.root.join(r"persist\s").display().to_string();
    let app_dir = world.apps().join("s").display().to_string();
    let expected = format!("s|1|64bit|local|install|s-1.zip|1|{app_dir}|{persist}|False");
    assert_eq!(vars.trim(), expected);

    let verbose = world.ok(&["update", "s", "--force", "--verbose"]);
    assert!(verbose.stderr.contains("just saying"), "{verbose}");
}

#[test]
fn a_failing_script_shows_its_output_and_rolls_back() {
    let world = World::new();
    world.set_config("trusted_buckets", json!(["local"]));
    world.manifest("local", "s", &app_with_scripts(&world, "1", &json!({})));
    world.ok(&["install", "s"]);

    let failing = json!({ "pre_install": ["Write-Output 'step one'", "throw 'boom'"] });
    world.manifest("local", "s", &app_with_scripts(&world, "2", &failing));
    let run = world.fails(&["update", "s"]);
    assert!(
        run.stderr.contains("pre_install script for 's' failed"),
        "{run}"
    );
    assert!(
        run.stderr.contains("step one"),
        "the output is shown on failure: {run}"
    );
    assert!(run.stderr.contains("rolled back to s 1"), "{run}");
    let payload = std::fs::read_to_string(world.current("s").join("payload.txt")).unwrap();
    assert_eq!(payload, "1");

    // A failing first install leaves nothing behind.
    world.manifest("local", "t", &app_with_scripts(&world, "1", &failing));
    world.fails(&["install", "t"]);
    assert!(!world.apps().join("t").exists());
}

#[test]
fn an_installer_that_breaks_out_fails_the_install() {
    // As nonportable manifests do when not run as administrator.
    let world = World::new();
    world.set_config("trusted_buckets", json!(["local"]));
    let script = [
        "if ($true) {",
        "    error \"Administrator rights are required to install $app.\"",
        "    break",
        "}",
        "Set-Content \"$dir\\installed.txt\" yes",
    ];
    let manifest = app_with_scripts(&world, "1", &json!({ "installer": { "script": script } }));
    world.manifest("local", "s", &manifest);
    let run = world.fails(&["install", "s"]);
    assert!(
        run.stderr
            .contains("Administrator rights are required to install s."),
        "{run}"
    );
    assert!(
        run.stderr.contains("installer script for 's' failed"),
        "{run}"
    );
    assert!(!world.apps().join("s").exists());
}

#[test]
fn apps_that_need_admin_rights_stop_before_downloading() {
    let world = World::new();
    world.set_config("trusted_buckets", json!(["local"]));
    let run = |args: &[&str]| {
        let mut command = world.command(std::path::Path::new(env!("CARGO_BIN_EXE_gelato")), args);
        common::Run::from(command.env("GELATO_TEST_ELEVATED", "0").output().unwrap())
    };

    let installer = json!({ "installer": { "script": [
        "if (!(is_admin)) {",
        "    error \"Administrator rights are required to install $app.\"",
        "    break",
        "}",
    ] } });
    world.manifest("local", "s", &app_with_scripts(&world, "1", &installer));
    let refused = run(&["install", "s"]);
    assert!(!refused.success, "{refused}");
    assert!(
        refused
            .stderr
            .contains("'s' needs administrator rights to install")
            && refused.stderr.contains("Run as administrator"),
        "{refused}"
    );
    assert!(!world.apps().join("s").exists());
    let cached = std::fs::read_dir(world.root.join("cache")).map_or(0, Iterator::count);
    assert_eq!(cached, 0, "nothing was downloaded");

    // Only the uninstall scripts decide for an uninstall.
    let uninstaller = json!({ "pre_uninstall": "if (-not (is_admin)) { abort 'admin' }" });
    world.manifest("local", "u", &app_with_scripts(&world, "1", &uninstaller));
    let first = run(&["install", "u"]);
    assert!(first.success, "{first}");
    let refused = run(&["uninstall", "u"]);
    assert!(!refused.success, "{refused}");
    assert!(
        refused
            .stderr
            .contains("'u' needs administrator rights to uninstall"),
        "{refused}"
    );
    assert!(world.current("u").exists());
}

#[test]
fn installers_and_uninstallers_run() {
    let world = World::new();
    world.set_config("trusted_buckets", json!(["local"]));
    let hooks = json!({
        "installer": { "script": "Set-Content \"$dir\\installed.txt\" $cmd" },
        "pre_uninstall": "Set-Content \"$env:GELATO_TEST_MARK\\pre.txt\" $cmd",
        "uninstaller": { "script": "Set-Content \"$env:GELATO_TEST_MARK\\uninstalled.txt\" $cmd" },
        "post_uninstall": "Set-Content \"$env:GELATO_TEST_MARK\\post.txt\" $cmd",
    });
    world.manifest("local", "s", &app_with_scripts(&world, "1", &hooks));
    let mark = world.dir.path().join("mark");
    std::fs::create_dir_all(&mark).unwrap();

    let run = |args: &[&str]| {
        let mut command = world.command(std::path::Path::new(env!("CARGO_BIN_EXE_gelato")), args);
        let run = common::Run::from(command.env("GELATO_TEST_MARK", &mark).output().unwrap());
        assert!(run.success, "{args:?}: {run}");
    };
    run(&["install", "s"]);
    let installed = std::fs::read_to_string(world.current("s").join("installed.txt")).unwrap();
    assert_eq!(installed.trim(), "install");

    run(&["uninstall", "s"]);
    for file in ["pre.txt", "uninstalled.txt", "post.txt"] {
        let text = std::fs::read_to_string(mark.join(file)).unwrap();
        assert_eq!(text.trim(), "uninstall", "{file}");
    }
}

#[test]
fn scripts_can_use_their_buckets_scripts_folder() {
    let world = World::new();
    world.set_config("trusted_buckets", json!(["local"]));
    let helpers = world.root.join(r"buckets\local\scripts\s");
    std::fs::create_dir_all(&helpers).unwrap();
    std::fs::write(
        helpers.join("helper.ps1"),
        "Set-Content \"$dir\\helped.txt\" ok",
    )
    .unwrap();
    let manifest = app_with_scripts(
        &world,
        "1",
        &json!({ "post_install": ". \"$bucketsdir\\$bucket\\scripts\\s\\helper.ps1\"" }),
    );
    world.manifest("local", "s", &manifest);
    world.ok(&["install", "s"]);
    assert!(world.current("s").join("helped.txt").is_file());
}

#[test]
fn scripts_change_the_environment_they_name() {
    // Scoop's helpers run under gelato's environment lock; they must still write the variable
    // the script names, not one named after the lock.
    let world = World::new();
    world.set_config("trusted_buckets", json!(["local"]));
    let manifest = app_with_scripts(
        &world,
        "1",
        &json!({
            "post_install": [
                "Add-Path -Path \"$dir\\tools\"",
                "Set-EnvVar -Name GELATO_SCRIPT_TEST -Value set",
                "env GELATO_SCRIPT_TEST2 $false two",
            ],
            "pre_uninstall": "Remove-Path -Path \"$dir\\tools\"",
        }),
    );
    world.manifest("local", "s", &manifest);
    world.ok(&["install", "s"]);
    let tools = world.current("s").join("tools").display().to_string();
    assert!(
        world
            .path_entries()
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&tools)),
        "{:?}",
        world.path_entries()
    );
    assert_eq!(world.env_var("GELATO_SCRIPT_TEST").as_deref(), Some("set"));
    assert_eq!(world.env_var("GELATO_SCRIPT_TEST2").as_deref(), Some("two"));
    assert_eq!(world.env_var(r"Local\gelato-environment"), None);

    world.ok(&["uninstall", "s"]);
    assert!(
        !world
            .path_entries()
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&tools))
    );
}

#[test]
fn failed_pre_uninstall_does_not_clobber_persisted_files() {
    let world = World::new();
    world.set_config("trusted_buckets", json!(["local"]));
    let (url1, hash1) = world.serve("/p1.zip", zip(&[("settings.ini", b"default")]));
    world.manifest(
        "local",
        "p",
        &json!({
            "version": "1",
            "url": url1,
            "hash": hash1,
            "persist": "settings.ini",
            "pre_uninstall": "throw 'stop before unlink'"
        }),
    );
    world.ok(&["install", "p"]);
    // Simulate an app saving atomically, breaking the hard link with newer content.
    let staged = world.current("p").join("settings.ini.tmp");
    std::fs::write(&staged, "newer user edit").unwrap();
    std::fs::rename(&staged, world.current("p").join("settings.ini")).unwrap();

    let (url2, hash2) = world.serve("/p2.zip", zip(&[("settings.ini", b"v2")]));
    world.manifest(
        "local",
        "p",
        &json!({ "version": "2", "url": url2, "hash": hash2, "persist": "settings.ini" }),
    );
    world.fails(&["update", "p"]);
    assert_eq!(
        std::fs::read_to_string(world.current("p").join("settings.ini")).unwrap(),
        "newer user edit",
        "pre_uninstall failure before unlink must not revert or rename user edits"
    );
    assert!(!world.current("p").join("settings.ini.original").exists());
}

#[test]
fn scripts_see_arch_url_and_session_env_and_test_registry_key() {
    let world = World::new();
    world.set_config("trusted_buckets", json!(["local"]));
    let (dep_url, dep_hash) =
        world.serve("/dep.zip", zip(&[("depcmd.cmd", b"@echo from-dep\r\n")]));
    world.manifest(
        "local",
        "dep",
        &json!({
            "version": "1",
            "url": dep_url,
            "hash": dep_hash,
            "bin": "depcmd.cmd",
            "env_set": { "GELATO_DEP_VAR": "from-session" }
        }),
    );
    let (app_url, app_hash) = world.serve("/app.zip", zip(&[("a.txt", b"a")]));
    world.manifest(
        "local",
        "consumer",
        &json!({
            "version": "1",
            "depends": ["dep"],
            "architecture": {
                "64bit": { "url": app_url, "hash": app_hash },
                "arm64": { "url": app_url, "hash": app_hash }
            },
            "post_install": [
                "$out = & depcmd.cmd",
                "Set-EnvVar -Name 'GELATO_SCRIPT_VAR' -Value 'isolated'",
                "$got = Get-EnvVar -Name 'GELATO_SCRIPT_VAR'",
                "Set-Content \"$dir\\seen.txt\" \"$url|$env:GELATO_DEP_VAR|$out|$got\""
            ]
        }),
    );
    world.ok(&["install", "consumer"]);
    let seen = std::fs::read_to_string(world.current("consumer").join("seen.txt")).unwrap();
    assert_eq!(
        seen.trim(),
        format!("{app_url}|from-session|from-dep|isolated")
    );
    assert_eq!(
        world.env_var("GELATO_SCRIPT_VAR").as_deref(),
        Some("isolated")
    );
}
