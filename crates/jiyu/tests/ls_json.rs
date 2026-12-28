use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use jiyu::daemon::{Api, ControlServer};
use jiyu_api::{
    ExcludedServer, HealthStatus, HostCheck, Place, RunningServer, Servers, StoppedName, UpgradeRefused,
};
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

fn servers() -> Servers {
    Servers {
        running: vec![RunningServer {
            url: "https://main.shop-2.localhost".to_owned(),
            collides_with: Some("https://main.shop.localhost".to_owned()),
            branch_now: None,
            rejected: Some(HostCheck {
                framework: "Vite".to_owned(),
                file: "vite.config.ts".to_owned(),
                diff: "+ allowedHosts: ['.localhost']".to_owned(),
            }),
            refused_upgrade: Some(UpgradeRefused { status: 403 }),
            network_url: None,
            place: Place {
                worktree: Some("/nonexistent/jiyu-ls-json/shop".to_owned()),
                repo: Some("shop".to_owned()),
                branch: Some("main".to_owned()),
                dir: "/nonexistent/jiyu-ls-json/shop/web".to_owned(),
            },
            pid: 100,
            pids: vec![100, 101],
            port: 5173,
            process_name: "node".to_owned(),
        }],
        stopped: vec![StoppedName {
            url: "https://blog.localhost".to_owned(),
            place: Place {
                worktree: None,
                repo: None,
                branch: None,
                dir: "/nonexistent/jiyu-ls-json/blog".to_owned(),
            },
            last_used: 1_700_000_000,
        }],
        excluded: vec![ExcludedServer {
            pid: 7,
            port: 9229,
            process_name: "node".to_owned(),
            reason: "port 9229".to_owned(),
            whose: jiyu_api::Whose::System,
        }],
        health: vec![HealthStatus {
            item: "trust".to_owned(),
            ok: false,
            cause: Some("the root CA is not trusted".to_owned()),
            fix: Some("jiyu trust".to_owned()),
            declined: false,
            lost: true,
        }],
        ..Servers::default()
    }
}

fn expected() -> Value {
    json!({
        "running": [{
            "url": "https://main.shop-2.localhost",
            "collides_with": "https://main.shop.localhost",
            "branch_now": null,
            "rejected": {
                "framework": "Vite",
                "file": "vite.config.ts",
                "diff": "+ allowedHosts: ['.localhost']"
            },
            "refused_upgrade": {"status": 403},
            "network_url": null,
            "place": {
                "worktree": "/nonexistent/jiyu-ls-json/shop",
                "repo": "shop",
                "branch": "main",
                "dir": "/nonexistent/jiyu-ls-json/shop/web"
            },
            "pid": 100,
            "pids": [100, 101],
            "port": 5173,
            "process_name": "node"
        }],
        "stopped": [{
            "url": "https://blog.localhost",
            "place": {"worktree": null, "repo": null, "branch": null, "dir": "/nonexistent/jiyu-ls-json/blog"},
            "last_used": 1_700_000_000
        }],
        "excluded": [{
            "pid": 7,
            "port": 9229,
            "process_name": "node",
            "reason": "port 9229",
            "whose": "system"
        }],
        "health": [{
            "item": "trust",
            "ok": false,
            "cause": "the root CA is not trusted",
            "fix": "jiyu trust",
            "declined": false,
            "lost": true
        }],
        "reserved": [],
        "reapprove": [],
        "unapproved": [],
        "network": null
    })
}

#[tokio::test]
async fn ls_json_prints_the_servers_in_their_pinned_shape() {
    let root = tempfile::Builder::new().prefix("j").tempdir().unwrap();
    let home: PathBuf = std::fs::canonicalize(root.path()).unwrap().join("h");
    std::fs::create_dir(&home).unwrap();
    let socket = home.join(".local/state/jiyu/run/jiyu.sock");

    let (_keep, shown) = watch::channel(Arc::new(servers()));
    let api = Api {
        servers: shown,
        ..Api::empty()
    };
    let server = ControlServer::bind(&socket).await.unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let daemon = tokio::spawn(server.serve(api, async {
        let _ = stopped.await;
    }));

    let output = tokio::time::timeout(
        Duration::from_secs(30),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jiyu"))
            .args(["ls", "--json"])
            .current_dir(&home)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .expect("jiyu ls --json finishes")
    .unwrap();

    stop.send(()).unwrap();
    daemon.await.unwrap().unwrap();

    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "jiyu ls --json failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed: Value = serde_json::from_str(&stdout).expect("jiyu ls --json prints one JSON document");
    assert_eq!(printed, expected());
    let read: Servers = serde_json::from_str(&stdout).expect("what it prints reads as the API's type");
    assert_eq!(read, servers());
}
