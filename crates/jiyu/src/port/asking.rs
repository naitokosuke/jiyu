use jiyu_api::{Holder, Place, RunningServer, Servers};

use super::before_asking;

fn server(pid: u32, pids: Vec<u32>) -> RunningServer {
    RunningServer {
        url: "https://main.shop.localhost".into(),
        collides_with: None,
        branch_now: None,
        rejected: None,
        refused_upgrade: None,
        network_url: None,
        place: Place {
            worktree: None,
            repo: None,
            branch: None,
            dir: "/src/shop".into(),
        },
        pid,
        pids,
        port: 3000,
        process_name: "node".into(),
    }
}

fn node(pid: u32) -> Holder {
    Holder {
        pid,
        process_name: "node".into(),
    }
}

const NAMED: &str = "It is the dev server of https://main.shop.localhost.";

#[test]
fn the_dev_server_that_holds_the_port_is_named_by_its_own_pid_or_one_of_its_processes() {
    let by_its_pid = Servers {
        running: vec![server(4121, Vec::new())],
        ..Servers::default()
    };
    assert!(before_asking(&by_its_pid, 3000, &node(4121)).contains(NAMED));

    let by_one_of_its_processes = Servers {
        running: vec![server(10, vec![10, 4121])],
        ..Servers::default()
    };
    assert!(before_asking(&by_one_of_its_processes, 3000, &node(4121)).contains(NAMED));

    let someone_else = Servers {
        running: vec![server(10, vec![10, 11])],
        ..Servers::default()
    };
    let said = before_asking(&someone_else, 3000, &node(4121));
    assert!(!said.contains(NAMED), "{said}");
    assert!(
        said.starts_with("Port 3000 is used by node (pid 4121)."),
        "{said}"
    );
}
