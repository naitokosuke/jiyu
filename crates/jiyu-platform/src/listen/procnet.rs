use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

const LISTEN: u8 = 0x0A;

struct Row {
    here: SocketAddr,
    there: SocketAddr,
    state: u8,
    inode: u64,
}

pub(super) fn serving(local: SocketAddr, peer: SocketAddr, side: super::Side) -> Vec<u32> {
    let inodes: HashSet<u64> = ["/proc/net/tcp", "/proc/net/tcp6"]
        .into_iter()
        .filter_map(|table| std::fs::read_to_string(table).ok())
        .flat_map(|text| text.lines().skip(1).filter_map(row).collect::<Vec<_>>())
        .filter(|row| {
            if row.state == LISTEN {
                side == super::Side::Server && super::covers(row.here, peer)
            } else {
                row.here == peer && row.there == local
            }
        })
        .map(|row| row.inode)
        .filter(|inode| *inode != 0)
        .collect();
    if inodes.is_empty() {
        return Vec::new();
    }
    holding(&inodes)
}

fn holding(inodes: &HashSet<u64>) -> Vec<u32> {
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    processes
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| {
                fds.filter_map(Result::ok).any(|fd| {
                    std::fs::read_link(fd.path()).is_ok_and(|target| {
                        socket_inode(&target.to_string_lossy()).is_some_and(|inode| inodes.contains(&inode))
                    })
                })
            })
        })
        .collect()
}

fn socket_inode(link: &str) -> Option<u64> {
    link.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()
}

fn row(line: &str) -> Option<Row> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    Some(Row {
        here: end(fields.get(1)?)?,
        there: end(fields.get(2)?)?,
        state: u8::from_str_radix(fields.get(3)?, 16).ok()?,
        inode: fields.get(9)?.parse().ok()?,
    })
}

fn end(text: &str) -> Option<SocketAddr> {
    let (addr, port) = text.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let ip = match addr.len() {
        8 => IpAddr::V4(Ipv4Addr::from(word(addr)?)),
        32 => {
            let mut octets = [0u8; 16];
            for (chunk, at) in octets.as_chunks_mut::<4>().0.iter_mut().zip((0..32).step_by(8)) {
                *chunk = word(addr.get(at..at + 8)?)?;
            }
            IpAddr::V6(Ipv6Addr::from(octets))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

fn word(hex: &str) -> Option<[u8; 4]> {
    u32::from_str_radix(hex, 16).ok().map(u32::to_ne_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_of_the_kernel_table_reads_as_its_two_ends() {
        let v4 = row("   0: 0100007F:2121 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0000000000000000 20 4 30 10 -1").unwrap();
        assert_eq!(v4.here, "127.0.0.1:8481".parse().unwrap());
        assert_eq!(v4.there, "127.0.0.1:50000".parse().unwrap());
        assert_eq!(v4.state, 0x01);
        assert_eq!(v4.inode, 4242);

        let v6 = row("   0: 00000000000000000000000001000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 77 1 0000000000000000 100 0 0 10 0").unwrap();
        assert_eq!(v6.here, "[::1]:3000".parse().unwrap());
        assert_eq!(v6.state, LISTEN);
        assert_eq!(v6.inode, 77);

        assert!(row("  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode").is_none());
    }

    #[test]
    fn only_a_socket_link_names_an_inode() {
        assert_eq!(socket_inode("socket:[4242]"), Some(4242));
        assert_eq!(socket_inode("pipe:[4242]"), None);
        assert_eq!(socket_inode("/dev/null"), None);
    }
}
