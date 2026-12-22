use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

const CHILD: &str = "JIYU_ACCEPT_BACKOFF_CHILD";
const TEST: &str = "a_full_descriptor_table_neither_spins_nor_floods_the_log_and_serving_resumes";
const SPARE_DESCRIPTORS: u64 = 4;
const HELD_CONNECTIONS: usize = 8;
const BURST: Duration = Duration::from_secs(2);
const WARNING: &str = "accepting a connection on this address failed";

#[test]
fn a_full_descriptor_table_neither_spins_nor_floods_the_log_and_serving_resumes() {
    if std::env::var_os(CHILD).is_some() {
        return child();
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--no-capture", "--test-threads=1"])
        .env(CHILD, "1")
        .env_remove("RUST_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let log = std::thread::spawn(move || {
        let mut log = String::new();
        let _ = stderr.read_to_string(&mut log);
        log
    });
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let addr: SocketAddr = reply(&mut stdout, "addr=").parse().unwrap();

    let before = cpu(&mut stdin, &mut stdout);
    let held: Vec<TcpStream> = (0..HELD_CONNECTIONS)
        .map(|_| TcpStream::connect(addr).unwrap())
        .collect();
    let knocks = knock_for(addr, BURST);
    let spent = cpu(&mut stdin, &mut stdout).saturating_sub(before);
    drop(held);

    let answer = redirect_answer(addr);
    drop(stdin);
    finish(&mut child);
    let log = log.join().unwrap();

    assert!(answer.starts_with("HTTP/1.1 307"), "{answer}\n{log}");
    let warnings = log.lines().filter(|line| line.contains(WARNING)).count();
    assert!(
        knocks >= 20,
        "only {knocks} connections were made during the burst"
    );
    assert_eq!(
        warnings, 1,
        "{warnings} warnings for {knocks} connections over the burst:\n{log}"
    );
    assert!(
        spent < Duration::from_millis(500),
        "the accept loop spent {spent:?} of processor time over a {BURST:?} burst"
    );
}

fn reply(stdout: &mut BufReader<ChildStdout>, prefix: &str) -> String {
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(stdout.read_line(&mut line).unwrap(), 0, "the child ended early");
        if let Some((_, value)) = line.trim_end().split_once(prefix) {
            return value.to_owned();
        }
    }
}

fn cpu(stdin: &mut ChildStdin, stdout: &mut BufReader<ChildStdout>) -> Duration {
    stdin.write_all(b"\n").unwrap();
    stdin.flush().unwrap();
    Duration::from_micros(reply(stdout, "cpu_us=").parse().unwrap())
}

fn knock_for(addr: SocketAddr, burst: Duration) -> usize {
    let end = Instant::now() + burst;
    let mut knocks = 0;
    while Instant::now() < end {
        if TcpStream::connect(addr).is_ok() {
            knocks += 1;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    knocks
}

fn redirect_answer(addr: SocketAddr) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(answer) = ask(addr) {
            return answer;
        }
        assert!(Instant::now() < deadline, "the listener never answered again");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn ask(addr: SocketAddr) -> Option<String> {
    let mut stream = TcpStream::connect(addr).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: main.shop.localhost\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    (!answer.is_empty()).then_some(answer)
}

fn finish(child: &mut Child) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("the child did not end once its stdin closed");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[allow(clippy::print_stdout, clippy::exit)]
fn child() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .init();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(|| {
            for line in std::io::stdin().lines() {
                if line.is_err() {
                    break;
                }
                let cpu = jiyu_platform::usage::of_this_process().cpu;
                println!("cpu_us={}", cpu.as_micros());
            }
            std::process::exit(0);
        });
        lower_descriptor_limit();
        println!("addr={addr}");
        jiyu_proxy::serve_redirect(listener).await;
    });
}

#[allow(clippy::undocumented_unsafe_blocks)]
fn lower_descriptor_limit() {
    let lowest_free = std::fs::File::open("/dev/null").unwrap();
    let limit = u64::try_from(lowest_free.as_raw_fd()).unwrap() + SPARE_DESCRIPTORS;
    drop(lowest_free);
    let mut rlimit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut rlimit) },
        0
    );
    rlimit.rlim_cur = limit;
    assert_eq!(
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const rlimit) },
        0
    );
}
