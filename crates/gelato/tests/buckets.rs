//! Git buckets: add, update, search, remove. Uses local repositories created with git.

mod common;

use std::path::Path;
use std::process::Command;

use common::{World, demo_app};

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(repo)
        .output()
        .expect("git is installed");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

/// A git repository holding a bucket with `apps` (name, manifest JSON).
fn repo(world: &World, apps: &[(&str, String)]) -> std::path::PathBuf {
    let repo = world.dir.path().join("remote");
    std::fs::create_dir_all(repo.join("bucket")).unwrap();
    std::fs::create_dir_all(repo.join(r"scripts\demo")).unwrap();
    std::fs::write(repo.join(r"scripts\demo\helper.ps1"), "# helper").unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=master"]);
    commit(&repo, apps, "initial");
    repo
}

fn commit(repo: &Path, apps: &[(&str, String)], message: &str) {
    for (name, json) in apps {
        std::fs::write(repo.join("bucket").join(format!("{name}.json")), json).unwrap();
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "--quiet", "-m", message]);
}

#[test]
fn buckets_are_cloned_updated_and_removed() {
    let world = World::new();
    let remote = repo(&world, &[("demo", demo_app(&world, "1.0").to_string())]);
    let url = remote.display().to_string();

    let run = world.ok(&["bucket", "add", "mine", &url]);
    assert!(run.stderr.contains("mine"), "{run}");
    let clone = world.root.join(r"buckets\mine");
    assert!(
        clone.join(r"scripts\demo\helper.ps1").is_file(),
        "scripts are exported"
    );
    let list = world.ok(&["bucket", "list"]);
    assert!(
        list.stdout.contains("mine") && list.stdout.contains('1'),
        "{list}"
    );
    assert!(
        world
            .fails(&["bucket", "add", "mine", &url])
            .stderr
            .contains("already")
    );
    world.fails(&["bucket", "add", "../evil", &url]);
    world.fails(&["bucket", "add", "nowhere"]);

    assert!(world.ok(&["search", "demo"]).stdout.contains("mine"));
    world.ok(&["install", "mine/demo"]);
    let info = world.ok(&["info", "demo"]);
    assert!(info.stdout.contains("mine"), "{info}");

    // A new commit upstream reaches the clone with `update`.
    commit(
        &remote,
        &[("demo", demo_app(&world, "2.0").to_string())],
        "demo 2.0",
    );
    let status = world.ok(&["status"]);
    assert!(
        status.stdout.contains("2.0"),
        "status fetches buckets: {status}"
    );
    world.ok(&["update"]);
    world.ok(&["update", "demo"]);
    assert_eq!(
        common::run_cmd(&world.shims().join("demo.cmd")),
        "demo 2.0 x"
    );

    // Removing the bucket leaves the app; it just can't be updated anymore.
    world.ok(&["bucket", "rm", "mine"]);
    assert!(!clone.exists());
    let run = world.ok(&["update", "demo"]);
    assert!(run.stderr.contains("isn't added anymore"), "{run}");
    world.fails(&["bucket", "rm", "mine"]);
}

/// A hash mismatch because the local copy of the bucket is behind: the hint says the bucket
/// has a fix (it is fetched to find out), and running the command again works.
#[test]
fn a_hash_mismatch_fixed_upstream_is_explained() {
    let world = World::new();
    let good = demo_app(&world, "1.0");
    let mut bad = good.clone();
    bad["hash"] = serde_json::json!("0".repeat(64));
    let remote = repo(&world, &[("demo", bad.to_string())]);
    world.ok(&["bucket", "add", "mine", &remote.display().to_string()]);
    commit(&remote, &[("demo", good.to_string())], "fix demo's hash");

    let run = world.fails(&["install", "demo"]);
    assert!(run.stderr.contains("hash check failed"), "{run}");
    assert!(
        run.stderr
            .contains("hint: bucket 'mine' was out of date and has a fixed manifest now"),
        "{run}"
    );
    world.ok(&["install", "demo"]);

    // A newer version upstream is named.
    let mut bad = demo_app(&world, "2.0");
    bad["hash"] = serde_json::json!("0".repeat(64));
    commit(
        &remote,
        &[("demo", bad.to_string())],
        "demo 2.0, wrong hash",
    );
    world.ok(&["update"]);
    commit(
        &remote,
        &[("demo", demo_app(&world, "3.0").to_string())],
        "demo 3.0",
    );
    let run = world.fails(&["update", "demo"]);
    assert!(run.stderr.contains("has 'demo' 3.0 now"), "{run}");

    // Unreachable: the hint says so.
    commit(&remote, &[("demo", bad.to_string())], "demo 2.0 again");
    world.ok(&["update"]);
    std::fs::remove_dir_all(&remote).unwrap();
    let run = world.fails(&["update", "demo"]);
    assert!(run.stderr.contains("couldn't check bucket 'mine'"), "{run}");
}

#[test]
fn a_scoopfile_brings_its_buckets_along() {
    let old = World::new();
    let remote = repo(&old, &[("demo", demo_app(&old, "1.0").to_string())]);
    let url = remote.display().to_string();
    old.ok(&["bucket", "add", "mine", &url]);
    old.ok(&["install", "mine/demo"]);
    let export = old.ok(&["export"]).stdout;
    let scoopfile: serde_json::Value = serde_json::from_str(&export).unwrap();
    assert_eq!(scoopfile["buckets"][0]["Name"], "mine");
    assert_eq!(scoopfile["buckets"][0]["Source"], url.as_str());

    // A new machine: the bucket gets cloned, then the app installed from it.
    let new = World::new();
    let file = new.dir.path().join("scoopfile.json");
    std::fs::write(&file, &export).unwrap();
    new.ok(&["import", &file.display().to_string()]);
    assert!(new.root.join(r"buckets\mine").is_dir());
    assert_eq!(common::run_cmd(&new.shims().join("demo.cmd")), "demo 1.0 x");
    // Importing again changes nothing.
    new.ok(&["import", &file.display().to_string()]);
}

#[test]
fn known_buckets_are_listed() {
    let world = World::new();
    let known = world.ok(&["bucket", "known"]);
    for name in ["main", "extras", "versions"] {
        assert!(known.stdout.contains(name), "{known}");
    }
    world.ok(&["bucket", "list"]);
}

/// An app that isn't in the added buckets but in one of Scoop's known ones: `install` and
/// `search` name the bucket to add. Bucket listings come from GitHub's API, cached for a day.
#[test]
fn apps_in_known_buckets_that_arent_added_are_pointed_out() {
    let world = World::new();
    world.manifest("main", "demo", &demo_app(&world, "1.0"));
    let listing = |names: &[&str]| {
        let mut tree = vec![
            serde_json::json!({ "path": "bucket", "type": "tree" }),
            serde_json::json!({ "path": "scripts/vscode.json", "type": "blob" }),
        ];
        for name in names {
            tree.push(serde_json::json!({ "path": format!("bucket/{name}.json"), "type": "blob" }));
        }
        serde_json::json!({ "tree": tree }).to_string().into_bytes()
    };
    let extras = "/api/repos/ScoopInstaller/Extras/git/trees/HEAD?recursive=1";
    let versions = "/api/repos/ScoopInstaller/Versions/git/trees/HEAD?recursive=1";
    let main = "/api/repos/ScoopInstaller/Main/git/trees/HEAD?recursive=1";
    world.server.put(extras, listing(&["vscode", "vscodium"]));
    world
        .server
        .put(versions, listing(&["vscode-insiders", "vscode"]));
    world.server.put(main, listing(&["vscode"]));

    let run = world.fails(&["install", "vscode"]);
    assert!(
        run.stderr.contains(
            "it's in the extras and versions buckets: add one with `gelato bucket add extras`"
        ),
        "{run}"
    );
    assert_eq!(world.server.hits(main), 0, "main is added: not asked");
    let run = world.fails(&["install", "vscodium"]);
    assert!(run.stderr.contains("`gelato bucket add extras`"), "{run}");
    assert_eq!(world.server.hits(extras), 1, "the listing is cached");

    let search = world.ok(&["search", "^vscod"]);
    assert!(
        search.stderr.contains("No matches in your buckets"),
        "{search}"
    );
    for text in ["vscode-insiders", "versions", "vscodium", "extras"] {
        assert!(search.stdout.contains(text), "{text}: {search}");
    }
    assert!(!search.stdout.contains("scripts"), "{search}");
    let json: serde_json::Value =
        serde_json::from_str(&world.ok(&["search", "^vscodium$", "--json"]).stdout).unwrap();
    assert_eq!(
        json,
        serde_json::json!([{
            "name": "vscodium",
            "version": null,
            "bucket": "extras",
            "bucket_added": false,
            "binaries": [],
        }])
    );

    // Nothing anywhere: the plain error.
    let run = world.fails(&["install", "nothing-like-it"]);
    assert!(run.stderr.contains("couldn't find manifest"), "{run}");
    assert!(
        world
            .ok(&["search", "nothing-like-it"])
            .stderr
            .contains("No matches found")
    );
}

#[test]
fn an_app_in_two_buckets_names_the_one_it_uses() {
    let world = World::new();
    world.manifest("a", "demo", &demo_app(&world, "1.0"));
    world.manifest("b", "demo", &demo_app(&world, "1.0"));
    let run = world.ok(&["install", "demo"]);
    assert!(run.stderr.contains("also in b"), "{run}");
    world.ok(&["uninstall", "demo"]);
    world.ok(&["install", "b/demo"]);
    assert!(
        world
            .fails(&["install", "c/demo"])
            .stderr
            .contains("isn't added")
    );
    assert!(
        world
            .fails(&["install", "a/nope"])
            .stderr
            .contains("couldn't find")
    );
}
