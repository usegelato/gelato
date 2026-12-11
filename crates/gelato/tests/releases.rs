//! `gelato update` replacing gelato itself from a (local) release. (Not named `selfupdate`:
//! Windows asks for elevation to run an exe with "update" in its name.)

mod common;

use std::path::PathBuf;

use common::{Run, World, zip};
use serde_json::json;

fn asset_name() -> String {
    let target = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };
    format!("gelato-{target}-pc-windows-msvc.zip")
}

/// A copy of gelato in its own folder, so it can replace itself.
fn installed_copy(world: &World) -> PathBuf {
    let dir = world.dir.path().join("gelato-bin");
    std::fs::create_dir_all(&dir).unwrap();
    let shim = common::ensure_shim_launcher();
    std::fs::copy(env!("CARGO_BIN_EXE_gelato"), dir.join("gelato.exe")).unwrap();
    std::fs::copy(shim, dir.join("gelato-shim.exe")).unwrap();
    std::fs::copy(
        shim.with_file_name("gelato-shim-gui.exe"),
        dir.join("gelato-shim-gui.exe"),
    )
    .unwrap();
    dir
}

fn publish(world: &World, tag: &str, archive: Vec<u8>, digest: Option<String>) {
    let (url, hash) = world.serve("/asset.zip", archive);
    let digest = digest.unwrap_or(format!("sha256:{hash}"));
    let release = json!({
        "tag_name": tag,
        "assets": [{ "name": asset_name(), "browser_download_url": url, "digest": digest }]
    });
    world
        .server
        .put("/release.json", release.to_string().into_bytes());
}

#[test]
fn gelato_replaces_itself_with_a_newer_release() {
    let world = World::new();
    let dir = installed_copy(&world);
    let exe = dir.join("gelato.exe");
    publish(
        &world,
        "v99.0.0",
        zip(&[
            ("gelato.exe", b"new exe"),
            ("gelato-shim.exe", b"new shim"),
            ("gelato-shim-gui.exe", b"new gui shim"),
        ]),
        None,
    );

    let run = Run::from(world.command(&exe, &["update"]).output().unwrap());
    assert!(run.success, "{run}");
    assert!(run.stderr.contains("99.0.0"), "{run}");
    assert_eq!(std::fs::read(&exe).unwrap(), b"new exe");
    assert_eq!(
        std::fs::read(dir.join("gelato-shim.exe")).unwrap(),
        b"new shim"
    );
    assert_eq!(
        std::fs::read(dir.join("gelato-shim-gui.exe")).unwrap(),
        b"new gui shim"
    );
    assert!(
        dir.join("gelato.exe.old").is_file(),
        "the running exe was renamed aside"
    );
}

/// Shims are copies of the launcher: a self-update rewrites them with the new one, a running
/// shim included, and leaves other files in the shims folder alone.
#[test]
fn shims_get_the_new_launcher() {
    use std::os::windows::fs::OpenOptionsExt;
    // A running program's image: readable and renamable, not writable.
    const FILE_SHARE_READ_DELETE: u32 = 1 | 4;

    let world = World::new();
    let dir = installed_copy(&world);
    let shims = world.shims();
    std::fs::create_dir_all(&shims).unwrap();
    for name in ["idle", "running"] {
        std::fs::write(shims.join(format!("{name}.exe")), b"old launcher").unwrap();
        std::fs::write(
            shims.join(format!("{name}.shim")),
            "path = \"C:\\Windows\\System32\\cmd.exe\"\r\n",
        )
        .unwrap();
    }
    std::fs::write(shims.join("other.exe"), b"not a shim").unwrap();
    let auto_update = world.apps().join(r"gelato\auto-update.exe");
    std::fs::create_dir_all(auto_update.parent().unwrap()).unwrap();
    std::fs::write(&auto_update, b"old auto launcher").unwrap();
    publish(
        &world,
        "v99.0.0",
        zip(&[
            ("gelato.exe", b"new exe"),
            ("gelato-shim.exe", b"new shim"),
            ("gelato-shim-gui.exe", b"new gui shim"),
        ]),
        None,
    );

    let running = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ_DELETE)
        .open(shims.join("running.exe"))
        .unwrap();
    let run = Run::from(
        world
            .command(&dir.join("gelato.exe"), &["update", "--verbose"])
            .output()
            .unwrap(),
    );
    drop(running);
    assert!(run.success, "{run}");
    assert!(run.stderr.contains("refreshed 2 shims"), "{run}");
    assert_eq!(std::fs::read(shims.join("idle.exe")).unwrap(), b"new shim");
    assert_eq!(
        std::fs::read(shims.join("running.exe")).unwrap(),
        b"new shim"
    );
    assert_eq!(
        std::fs::read(&auto_update).unwrap(),
        b"new gui shim",
        "auto-update launcher refreshed"
    );
    assert_eq!(
        std::fs::read(shims.join("other.exe")).unwrap(),
        b"not a shim"
    );
    assert!(shims.join("running.exe.old").is_file());
}

/// The two files are replaced together or not at all: a shim launcher that can't be replaced
/// (here, opened without sharing delete access) leaves gelato.exe at its old version too.
#[test]
fn gelato_and_its_shim_launcher_are_replaced_together() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;

    let world = World::new();
    let dir = installed_copy(&world);
    let exe = dir.join("gelato.exe");
    let original = std::fs::read(&exe).unwrap();
    publish(
        &world,
        "v99.0.0",
        zip(&[
            ("gelato.exe", b"new exe"),
            ("gelato-shim.exe", b"new shim"),
            ("gelato-shim-gui.exe", b"new gui shim"),
        ]),
        None,
    );

    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(dir.join("gelato-shim.exe"))
        .unwrap();
    let run = Run::from(world.command(&exe, &["update"]).output().unwrap());
    drop(held);
    assert!(run.success, "a failed self-update is a warning: {run}");
    assert!(run.stderr.contains("gelato-shim.exe"), "{run}");
    assert!(
        std::fs::read(&exe).unwrap() == original,
        "gelato.exe was replaced alone"
    );
    assert!(std::fs::read(dir.join("gelato-shim.exe")).unwrap() != b"new shim");
    assert_eq!(
        World::names(&dir),
        ["gelato-shim-gui.exe", "gelato-shim.exe", "gelato.exe"]
    );
}

#[test]
fn a_bad_release_changes_nothing() {
    let world = World::new();
    let dir = installed_copy(&world);
    let exe = dir.join("gelato.exe");
    let original = std::fs::read(&exe).unwrap();
    // A failed self-update is a warning: the buckets still get updated.
    let update = || {
        let run = Run::from(world.command(&exe, &["update"]).output().unwrap());
        assert!(run.success, "{run}");
        run.stderr
    };

    let archive = zip(&[
        ("gelato.exe", b"new exe"),
        ("gelato-shim.exe", b"new shim"),
        ("gelato-shim-gui.exe", b"new gui shim"),
    ]);
    let zeros = Some(format!("sha256:{}", "0".repeat(64)));
    publish(&world, "v99.0.0", archive.clone(), zeros);
    assert!(update().contains("hash check failed"));

    let md5 = Some(format!("md5:{}", "0".repeat(32)));
    publish(&world, "v99.0.0", archive, md5);
    assert!(update().contains("unexpected digest type"));

    publish(&world, "v99.0.0", zip(&[("gelato.exe", b"only one")]), None);
    assert!(update().contains("lacks gelato-shim.exe"));

    let release = json!({ "tag_name": "v99.0.0", "assets": [] });
    world
        .server
        .put("/release.json", release.to_string().into_bytes());
    assert!(update().contains("has no gelato-"));

    world.server.put("/release.json", b"{not json".to_vec());
    assert!(update().contains("can't check for a gelato update"));

    assert_eq!(std::fs::read(&exe).unwrap(), original);
    assert!(!dir.join("gelato.exe.old").exists());

    // Not newer: nothing to do.
    publish(&world, "v0.0.1", Vec::new(), None);
    assert!(!update().contains("warning"));
}
