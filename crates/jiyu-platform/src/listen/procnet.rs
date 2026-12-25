use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

const LISTEN: u8 = 0x0A;

struct Row {
    here: SocketAddr,
    there: SocketAddr,
    state: u8,
    uid: u32,
    inode: u64,
}

const TABLES: [&str; 2] = ["/proc/net/tcp", "/proc/net/tcp6"];

pub(super) fn connecting_uid(local: SocketAddr, peer: SocketAddr) -> Option<u32> {
    TABLES
        .into_iter()
        .filter_map(|table| std::fs::read_to_string(table).ok())
        .find_map(|text| uid_of_connection(&text, local, peer))
}

fn uid_of_connection(table: &str, local: SocketAddr, peer: SocketAddr) -> Option<u32> {
    table
        .lines()
        .skip(1)
        .filter_map(row)
        .find(|row| row.state != LISTEN && row.inode != 0 && row.here == peer && row.there == local)
        .map(|row| row.uid)
}

pub(super) fn serving(local: SocketAddr, peer: SocketAddr, side: super::Side) -> Vec<u32> {
    let inodes: HashSet<u64> = TABLES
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
        uid: fields.get(7)?.parse().ok()?,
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
    Some(SocketAddr::new(ip.to_canonical(), port))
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
        assert_eq!(v4.uid, 1000);
        assert_eq!(v4.inode, 4242);

        let v6 = row("   0: 00000000000000000000000001000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 77 1 0000000000000000 100 0 0 10 0").unwrap();
        assert_eq!(v6.here, "[::1]:3000".parse().unwrap());
        assert_eq!(v6.state, LISTEN);
        assert_eq!(v6.inode, 77);

        let mapped = row("   0: 0000000000000000FFFF00000100007F:2121 0000000000000000FFFF00000100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 78 1 0000000000000000 20 4 30 10 -1").unwrap();
        assert_eq!(mapped.here, "127.0.0.1:8481".parse().unwrap());
        assert_eq!(mapped.there, "127.0.0.1:50000".parse().unwrap());

        assert!(row("  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode").is_none());
    }

    const TABLE: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:2121 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 100 1 0000000000000000 100 0 0 10 0
   1: 0100007F:C350 0100007F:2121 01 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0000000000000000 20 4 30 10 -1
   2: 0100007F:C351 0100007F:2121 01 00000000:00000000 00:00000000 00000000  1001        0 4343 1 0000000000000000 20 4 30 10 -1
   3: 0100007F:C352 0100007F:2121 06 00000000:00000000 03:00000F9F 00000000     0        0 0 3 0000000000000000
   4: 0100007F:2121 0100007F:C350 01 00000000:00000000 00:00000000 00000000  2000        0 4444 1 0000000000000000 20 4 30 10 -1
   5: 0000000000000000FFFF00000100007F:C354 0000000000000000FFFF00000100007F:2121 01 00000000:00000000 00:00000000 00000000  1002        0 4545 1 0000000000000000 20 4 30 10 -1
";

    #[test]
    fn the_owner_of_a_connection_is_the_uid_of_its_connecting_row() {
        let local: SocketAddr = "127.0.0.1:8481".parse().unwrap();
        let client = |port: u16| SocketAddr::from(([127, 0, 0, 1], port));

        assert_eq!(uid_of_connection(TABLE, local, client(50000)), Some(1000));
        assert_eq!(
            uid_of_connection(TABLE, local, client(50001)),
            Some(1001),
            "another user's client reads as that user"
        );
        assert_eq!(
            uid_of_connection(TABLE, local, client(50004)),
            Some(1002),
            "a dual-stack client listed under its IPv4-mapped address reads as that IPv4 client"
        );
        assert_eq!(
            uid_of_connection(TABLE, local, client(50002)),
            None,
            "a socket in TIME_WAIT belongs to nobody"
        );
        assert_eq!(
            uid_of_connection(TABLE, local, client(50003)),
            None,
            "no row connects from there"
        );
        assert_eq!(
            uid_of_connection(TABLE, client(50000), local),
            Some(2000),
            "the accepted end is read from its own row"
        );
        assert_eq!(
            uid_of_connection(TABLE, SocketAddr::from(([0, 0, 0, 0], 0)), local),
            None,
            "a listener is no connection"
        );
    }

    #[test]
    fn only_a_socket_link_names_an_inode() {
        assert_eq!(socket_inode("socket:[4242]"), Some(4242));
        assert_eq!(socket_inode("pipe:[4242]"), None);
        assert_eq!(socket_inode("/dev/null"), None);
    }
}
