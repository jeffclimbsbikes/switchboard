//! Needs a small disk to fill, at `BLACKBOX_SMALL_DISK`: the Compose service `blackbox-rs` has one.
//! Without it these pass without doing anything.

use std::io::{ErrorKind, Write as _};
use std::path::Path;

use blackbox::{Sandbox, free_port, mcp_status, sign_in, try_register};
use serde_json::json;
use tokio::sync::Mutex;

/// The two tests share the disk, and each fills it.
static DISK: Mutex<()> = Mutex::const_new(());

fn disk() -> Option<tempfile::TempDir> {
    let small = std::env::var("BLACKBOX_SMALL_DISK").ok();
    let Some(small) = small.filter(|s| !s.is_empty()) else {
        eprintln!("skipped: BLACKBOX_SMALL_DISK is not set");
        return None;
    };
    let space = rustix::fs::statvfs(small.as_str()).expect("the small disk");
    assert!(
        space.f_blocks * space.f_frsize < 64 * 1024 * 1024,
        "{small} is too large to fill"
    );
    Some(
        tempfile::Builder::new()
            .prefix("sb-")
            .tempdir_in(small)
            .expect("a directory on it"),
    )
}

fn fill(path: &Path) {
    let mut file = std::fs::File::create(path).expect("a filler");
    let mut size = 64 * 1024;
    while size > 0 {
        match file.write(&vec![1; size]) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::StorageFull => size >>= 1,
            Err(error) => panic!("{error}"),
        }
    }
}

#[tokio::test]
async fn on_a_full_disk_writes_fail_clearly_nothing_is_lost_and_space_brings_it_back() {
    let _one = DISK.lock().await;
    let Some(disk) = disk() else { return };
    let sandbox = Sandbox::new();
    let state = disk.path().join("state");
    let server = sandbox.sign_in_server(json!({ "state_dir": state })).await;
    let before = sign_in(&server.url()).await;

    let filler = disk.path().join("filler");
    fill(&filler);
    let mut failure = String::new();
    for _ in 0..1_000 {
        if let Err(error) = try_register(&server.url()).await {
            failure = error.to_string();
            break;
        }
    }
    assert!(
        failure.starts_with("register: 5") && failure.contains("{\"error\":\"server_error\""),
        "{failure}"
    );
    assert!(server.proc().output().contains("disk is full"));
    assert_eq!(server.proc().result(), None);
    let url = server.url();
    assert_eq!(mcp_status(&url, Some(&before.access)).await.ok(), Some(200));
    let client = blackbox::Mcp::connect(&url, Some(&before.access)).await;
    assert_eq!(
        client.call("sessions", json!({})).await.data,
        json!({ "sessions": [] })
    );

    std::fs::remove_file(filler).expect("space again");
    let after = sign_in(&url).await;
    server.kill9().await;
    server.start(&sandbox).await;
    assert_eq!(mcp_status(&url, Some(&before.access)).await.ok(), Some(200));
    assert_eq!(mcp_status(&url, Some(&after.access)).await.ok(), Some(200));
}

#[tokio::test]
async fn a_first_start_on_a_full_disk_exits_saying_why_and_succeeds_with_space() {
    let _one = DISK.lock().await;
    let Some(disk) = disk() else { return };
    let sandbox = Sandbox::new();
    let state = disk.path().join("state");
    let settings = sandbox.settings(free_port(), json!({ "state_dir": state }));
    let config = sandbox.write_config(&settings);
    let filler = disk.path().join("filler");
    fill(&filler);
    let out = sandbox.cli(&["serve", "--config", &config]).await;
    assert_eq!(out.code, Some(1));
    assert!(
        ["disk is full", "ENOSPC", "disk I/O error", "No space left"]
            .iter()
            .any(|why| out.stderr.contains(why)),
        "{}",
        out.stderr
    );

    std::fs::remove_file(filler).expect("space again");
    let server = sandbox.sign_in_server(json!({ "state_dir": state })).await;
    sign_in(&server.url()).await;
}
