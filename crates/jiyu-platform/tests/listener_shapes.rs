use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use jiyu_platform::listen::listening_tcp;
use socket2::{Domain, Socket, Type};

const SHAPE: &str = "JIYU_TEST_LISTENER_SHAPE";
const READY: &str = "jiyu-shape-ready";

const V4_LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
const V4_ANY: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
const V6_LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0);
const V6_ANY: SocketAddr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0);
const V4_MAPPED_LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()), 0);

fn bound(addr: SocketAddr, configure: impl FnOnce(&Socket)) -> Socket {
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, None).unwrap();
    configure(&socket);
    socket.bind(&addr.into()).unwrap();
    socket
}

fn listening(addr: SocketAddr, configure: impl FnOnce(&Socket)) -> Socket {
    let socket = bound(addr, configure);
    socket.listen(128).unwrap();
    socket
}

fn port(socket: &Socket) -> u16 {
    socket.local_addr().unwrap().as_socket().unwrap().port()
}

fn v6_only(only: bool) -> impl FnOnce(&Socket) {
    move |socket| socket.set_only_v6(only).unwrap()
}

fn plain(_: &Socket) {}

fn reuse_port(socket: &Socket) {
    socket.set_reuse_port(true).unwrap();
}

fn report(words: &[String]) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "\n{READY} {}", words.join(" ")).unwrap();
    out.flush().unwrap();
}

#[allow(
    clippy::zombie_processes,
    reason = "the child is meant to outlive this process, which is how the listener comes to be held by it alone"
)]
fn hand_to_sleep(socket: &Socket) -> u32 {
    socket.set_cloexec(false).unwrap();
    Command::new("/bin/sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
        .id()
}

fn wait_for_stdin_to_close() {
    let mut rest = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut rest);
}

#[test]
fn helper_shape() {
    let Ok(shape) = std::env::var(SHAPE) else {
        return;
    };
    let (name, arg) = shape.split_once(':').unwrap_or((shape.as_str(), ""));
    let mut held = Vec::new();
    let mut udp = Vec::new();
    match name {
        "v4-loopback" => held.push(listening(V4_LOOPBACK, plain)),
        "v4-any" => held.push(listening(V4_ANY, plain)),
        "v6-loopback" => held.push(listening(V6_LOOPBACK, v6_only(true))),
        "v6-any" => held.push(listening(V6_ANY, v6_only(true))),
        "dual-stack" => held.push(listening(V6_ANY, v6_only(false))),
        "v4-mapped" => held.push(listening(V4_MAPPED_LOOPBACK, v6_only(false))),
        "bound" => held.push(bound(V4_LOOPBACK, plain)),
        "udp" => {
            let tcp = listening(V4_LOOPBACK, plain);
            udp.push(UdpSocket::bind((Ipv4Addr::LOCALHOST, port(&tcp))).unwrap());
            udp.push(UdpSocket::bind(V4_LOOPBACK).unwrap());
            held.push(tcp);
        }
        "many" => {
            for _ in 0..arg.parse::<usize>().unwrap() {
                held.push(listening(V4_LOOPBACK, plain));
            }
        }
        "reuseport" => {
            let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), arg.parse().unwrap());
            held.push(listening(addr, reuse_port));
        }
        "hand" | "hand-and-exit" => {
            let socket = listening(V4_LOOPBACK, plain);
            let child = hand_to_sleep(&socket);
            report(&[port(&socket).to_string(), child.to_string()]);
            if name == "hand-and-exit" {
                return;
            }
            held.push(socket);
        }
        "flash" => {
            listening(V4_LOOPBACK, plain);
            return;
        }
        other => panic!("unknown shape {other}"),
    }
    if name != "hand" {
        let ports: Vec<String> = held.iter().map(|socket| port(socket).to_string()).collect();
        report(&ports);
    }
    wait_for_stdin_to_close();
    drop(udp);
}

struct Helper {
    child: Child,
    words: Vec<String>,
}

impl Helper {
    fn spawn(shape: &str) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "helper_shape", "--nocapture", "--test-threads=1"])
            .env(SHAPE, shape)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let words = ready_line(child.stdout.take().unwrap());
        Self { child, words }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn port(&self) -> u16 {
        self.words[0].parse().unwrap()
    }

    fn ports(&self) -> Vec<u16> {
        self.words.iter().map(|word| word.parse().unwrap()).collect()
    }

    fn wait(&mut self) {
        self.child.wait().unwrap();
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ready_line(stdout: ChildStdout) -> Vec<String> {
    for line in BufReader::new(stdout).lines() {
        let line = line.unwrap();
        if let Some((_, rest)) = line.split_once(READY) {
            return rest.split_whitespace().map(str::to_owned).collect();
        }
    }
    panic!("the helper exited before it was ready");
}

fn listed_for(pid: u32) -> Vec<SocketAddr> {
    let mut addrs: Vec<SocketAddr> = listening_tcp()
        .unwrap()
        .into_iter()
        .filter(|socket| socket.pid == pid)
        .map(|socket| socket.addr)
        .collect();
    addrs.sort_unstable();
    addrs
}

fn pids_on(port: u16) -> Vec<u32> {
    let mut pids: Vec<u32> = listening_tcp()
        .unwrap()
        .into_iter()
        .filter(|socket| socket.addr.port() == port)
        .map(|socket| socket.pid)
        .collect();
    pids.sort_unstable();
    pids
}

struct Orphan(u32);

impl Drop for Orphan {
    fn drop(&mut self) {
        let Ok(pid) = libc::pid_t::try_from(self.0) else {
            return;
        };
        #[allow(
            clippy::undocumented_unsafe_blocks,
            reason = "kill takes a pid and a signal and touches no memory of this process"
        )]
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

fn assert_listed(shape: &str, ip: impl Into<IpAddr>) {
    let helper = Helper::spawn(shape);
    assert_eq!(
        listed_for(helper.pid()),
        [SocketAddr::new(ip.into(), helper.port())],
        "{shape}"
    );
}

#[test]
fn an_ipv4_listener_on_loopback_reads_as_loopback() {
    assert_listed("v4-loopback", Ipv4Addr::LOCALHOST);
}

#[test]
fn an_ipv4_listener_on_every_interface_reads_as_unspecified() {
    assert_listed("v4-any", Ipv4Addr::UNSPECIFIED);
}

#[test]
fn an_ipv6_listener_on_loopback_reads_as_ipv6_loopback() {
    assert_listed("v6-loopback", Ipv6Addr::LOCALHOST);
}

#[test]
fn an_ipv6_only_listener_on_every_interface_reads_as_ipv6_unspecified() {
    assert_listed("v6-any", Ipv6Addr::UNSPECIFIED);
}

#[test]
fn a_dual_stack_listener_reads_once_as_ipv6_unspecified() {
    assert_listed("dual-stack", Ipv6Addr::UNSPECIFIED);
}

#[test]
fn an_ipv6_socket_on_an_ipv4_mapped_loopback_reads_as_ipv4_loopback() {
    let helper = Helper::spawn("v4-mapped");
    let listed = listed_for(helper.pid());
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].port(), helper.port());
    assert_eq!(listed[0].ip().to_canonical(), Ipv4Addr::LOCALHOST, "{listed:?}");
}

#[test]
fn a_socket_bound_but_not_listening_is_not_listed() {
    let helper = Helper::spawn("bound");
    assert_eq!(listed_for(helper.pid()), []);
    assert!(!pids_on(helper.port()).contains(&helper.pid()));
}

#[test]
fn udp_sockets_are_not_listed_beside_a_listener_on_the_same_port() {
    let helper = Helper::spawn("udp");
    assert_eq!(
        listed_for(helper.pid()),
        [SocketAddr::new(Ipv4Addr::LOCALHOST.into(), helper.port())]
    );
}

#[test]
fn every_listener_of_a_process_with_many_is_listed() {
    let helper = Helper::spawn("many:64");
    let mut expected: Vec<SocketAddr> = helper
        .ports()
        .into_iter()
        .map(|port| SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port))
        .collect();
    expected.sort_unstable();
    assert_eq!(expected.len(), 64);
    assert_eq!(listed_for(helper.pid()), expected);
}

#[test]
fn a_port_two_processes_share_through_so_reuseport_is_listed_for_both() {
    let first = Helper::spawn("reuseport:0");
    let second = Helper::spawn(&format!("reuseport:{}", first.port()));
    assert_eq!(second.port(), first.port());
    let mut both = vec![first.pid(), second.pid()];
    both.sort_unstable();
    assert_eq!(pids_on(first.port()), both);
}

#[test]
fn a_listener_handed_to_a_child_is_listed_for_whoever_still_holds_it() {
    let parent = Helper::spawn("hand");
    let child = Orphan(parent.words[1].parse().unwrap());
    let port = parent.port();
    let holders = [parent.pid(), child.0];
    let listed = pids_on(port);
    assert!(!listed.is_empty(), "the shared listener is listed");
    assert!(
        listed.iter().all(|pid| holders.contains(pid)),
        "{listed:?} {holders:?}"
    );
    drop(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while pids_on(port) != [parent.pid()] && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        pids_on(port),
        [parent.pid()],
        "the parent alone holds it once the child exits"
    );
}

#[test]
fn a_listener_whose_parent_exits_is_listed_for_the_child_that_inherited_it() {
    let mut parent = Helper::spawn("hand-and-exit");
    let child = Orphan(parent.words[1].parse().unwrap());
    let port = parent.port();
    parent.wait();
    assert_eq!(pids_on(port), [child.0]);
    let sockets = listening_tcp().unwrap();
    let inherited = sockets.iter().find(|socket| socket.pid == child.0).unwrap();
    assert_eq!(inherited.process_name, "sleep");
}

#[test]
fn processes_that_exit_while_being_read_leave_the_rest_readable() {
    let steady = Helper::spawn("v4-loopback");
    let expected = [SocketAddr::new(Ipv4Addr::LOCALHOST.into(), steady.port())];
    let exe = std::env::current_exe().unwrap();
    let flashing = std::thread::spawn(move || {
        for _ in 0..16 {
            Command::new(&exe)
                .args(["--exact", "helper_shape", "--test-threads=1"])
                .env(SHAPE, "flash")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
        }
    });
    let mut reads = 0;
    while !flashing.is_finished() || reads == 0 {
        let sockets = listening_tcp().unwrap();
        let steady_listed: Vec<SocketAddr> = sockets
            .iter()
            .filter(|socket| socket.pid == steady.pid())
            .map(|socket| socket.addr)
            .collect();
        assert_eq!(steady_listed, expected);
        assert!(
            sockets.iter().all(|socket| socket.addr.port() != 0),
            "{sockets:?}"
        );
        reads += 1;
    }
    flashing.join().unwrap();
}
