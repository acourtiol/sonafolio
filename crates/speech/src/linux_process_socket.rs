//! Linux helpers for binding local HTTP traffic to the child process that
//! owns the server socket. Call before writing request headers or bodies.

use std::{
    collections::HashSet,
    fs,
    net::{IpAddr, TcpStream},
    path::PathBuf,
};

/// Return true only if `pid` owns the server-side accepted endpoint for this
/// exact established localhost connection.
///
/// Linux exposes the accepted socket inode through `/proc/<pid>/fd` and the
/// endpoint tuple through `/proc/net/tcp{,6}`. We require both to agree with
/// the client's kernel-reported local and peer addresses.
#[cfg(target_os = "linux")]
pub(crate) fn child_owns_connection(pid: u32, stream: &TcpStream) -> bool {
    let (Ok(local), Ok(peer)) = (stream.local_addr(), stream.peer_addr()) else {
        return false;
    };
    let local_ip = local.ip().to_canonical();
    let peer_ip = peer.ip().to_canonical();
    if !local_ip.is_loopback() || !peer_ip.is_loopback() {
        return false;
    }
    let Ok(inodes) = process_socket_inodes(pid) else {
        return false;
    };
    if inodes.is_empty() {
        return false;
    }
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .into_iter()
        .any(|table| {
            fs::read_to_string(table).ok().is_some_and(|text| {
                text.lines().skip(1).any(|line| {
                    tcp_row_matches(line, &inodes, local_ip, local.port(), peer_ip, peer.port())
                })
            })
        })
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn child_owns_connection(_pid: u32, _stream: &TcpStream) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn process_socket_inodes(pid: u32) -> std::io::Result<HashSet<u64>> {
    let directory = PathBuf::from(format!("/proc/{pid}/fd"));
    let mut sockets = HashSet::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let target = match fs::read_link(entry.path()) {
            Ok(target) => target,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(error);
            }
            Err(_) => continue,
        };
        if let Some(inode) = target
            .to_str()
            .and_then(|target| target.strip_prefix("socket:["))
            .and_then(|target| target.strip_suffix(']'))
            .and_then(|inode| inode.parse().ok())
        {
            sockets.insert(inode);
        }
    }
    Ok(sockets)
}

#[cfg(target_os = "linux")]
fn tcp_row_matches(
    line: &str,
    inodes: &HashSet<u64>,
    client_ip: IpAddr,
    client_port: u16,
    server_ip: IpAddr,
    server_port: u16,
) -> bool {
    let fields = line.split_whitespace().collect::<Vec<_>>();
    if fields.len() < 10 || fields[3] != "01" {
        return false;
    }
    let (Some((local_ip, local_port)), Some((remote_ip, remote_port)), Some(inode)) = (
        parse_endpoint(fields[1]),
        parse_endpoint(fields[2]),
        fields[9].parse::<u64>().ok(),
    ) else {
        return false;
    };
    inodes.contains(&inode)
        && local_ip.is_loopback()
        && remote_ip.is_loopback()
        && local_ip == server_ip
        && local_port == server_port
        && remote_ip == client_ip
        && remote_port == client_port
}

#[cfg(target_os = "linux")]
fn parse_endpoint(value: &str) -> Option<(IpAddr, u16)> {
    let (address, port) = value.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    if address.len() == 8 {
        let bytes = u32::from_str_radix(address, 16).ok()?.to_le_bytes();
        Some((IpAddr::V4(bytes.into()), port))
    } else if address.len() == 32 {
        // /proc/net/tcp6 prints each 32-bit word in native byte order.
        let mut bytes = [0u8; 16];
        for (index, word) in address.as_bytes().as_chunks::<8>().0.iter().enumerate() {
            let word = std::str::from_utf8(word).ok()?;
            bytes[index * 4..index * 4 + 4]
                .copy_from_slice(&u32::from_str_radix(word, 16).ok()?.to_le_bytes());
        }
        Some((IpAddr::V6(bytes.into()).to_canonical(), port))
    } else {
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn proc_socket_match_requires_established_exact_loopback_tuple_and_inode() {
        let owned = HashSet::from([42]);
        // Child side: server port 8080, peer is this client's ephemeral 49153.
        let row =
            "  0: 0100007F:1F90 0100007F:C001 01 00000000:00000000 00:00000000 00000000 1000 0 42";
        assert!(tcp_row_matches(
            row,
            &owned,
            IpAddr::V4("127.0.0.1".parse().unwrap()),
            49_153,
            IpAddr::V4("127.0.0.1".parse().unwrap()),
            8080,
        ));
        assert!(!tcp_row_matches(
            row.replace(" 01 ", " 0A ").as_str(),
            &owned,
            IpAddr::V4("127.0.0.1".parse().unwrap()),
            49_153,
            IpAddr::V4("127.0.0.1".parse().unwrap()),
            8080,
        ));
        assert!(!tcp_row_matches(
            row,
            &HashSet::from([43]),
            IpAddr::V4("127.0.0.1".parse().unwrap()),
            49_153,
            IpAddr::V4("127.0.0.1".parse().unwrap()),
            8080,
        ));
    }

    #[test]
    fn proc_tcp_ipv4_addresses_are_decoded_in_kernel_byte_order() {
        assert_eq!(
            parse_endpoint("0100007F:1F90"),
            Some((IpAddr::V4("127.0.0.1".parse().unwrap()), 8080))
        );
        assert_eq!(
            parse_endpoint("0000000000000000FFFF00000100007F:1F90"),
            Some((IpAddr::V4("127.0.0.1".parse().unwrap()), 8080))
        );
    }
}
