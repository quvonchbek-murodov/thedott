use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

/// Each worktree gets so many ports in a row, because a project may start several servers.
const BLOCK: u16 = 10;
const FIRST: u16 = 3100;
/// Up to 4999, because macOS itself uses 5000.
const BLOCKS: u16 = 190;
/// MySQL is at 3306, even if it isn’t running now.
const MYSQL_BLOCK: u16 = 3300;
/// A port of this Mac answers at once, or not at all.
const PATIENCE: Duration = Duration::from_millis(100);

/// The first port of each worktree by path, with ones for `paths` added. Those of folders that are gone are free again.
/// Blocks while it tries which ports are in use.
pub fn assigned(known: &BTreeMap<String, u16>, paths: &[String]) -> BTreeMap<String, u16> {
    let is_kept = |path: &str| Path::new(path).is_dir() && !paths.iter().any(|new| new == path);
    let mut ports: BTreeMap<_, _> =
        known.iter().filter(|(path, _)| is_kept(path)).map(|(path, port)| (path.clone(), *port)).collect();
    for path in paths {
        let is_taken = |port: u16| ports.values().any(|taken| taken.abs_diff(port) < BLOCK);
        let first = start(path);
        let mut blocks = (0..BLOCKS).map(|offset| FIRST + (first + offset) % BLOCKS * BLOCK);
        // Without a free one, the project uses its own port as it always did.
        if let Some(port) = blocks.find(|port| *port != MYSQL_BLOCK && !is_taken(*port) && is_free(*port)) {
            ports.insert(path.clone(), port);
        }
    }
    ports
}

/// What tells programs in a terminal that starts in this folder which port to use. A `PORT` that is there already stays.
pub fn set(known: &BTreeMap<String, u16>, directory: &Path, environment: &mut HashMap<String, String>) {
    let around = known.iter().filter(|(path, _)| directory.starts_with(path));
    let Some((_, port)) = around.max_by_key(|(path, _)| path.len()) else { return };
    environment.entry("PORT".into()).or_insert_with(|| port.to_string());
    environment.insert("THEDOTT_PORT".into(), port.to_string());
}

/// Where to look first, so that a worktree with the same path gets the same port again if it can. FNV-1a, because the
/// standard library may change how it hashes.
fn start(path: &str) -> u16 {
    let hash = path
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    (hash % u64::from(BLOCKS)) as u16
}

/// Whether nothing answers on any port of the block. Listening there to find out could make the firewall ask.
fn is_free(first: u16) -> bool {
    let answers = |address: SocketAddr| TcpStream::connect_timeout(&address, PATIENCE).is_ok();
    (first..first + BLOCK)
        .all(|port| !answers((Ipv4Addr::LOCALHOST, port).into()) && !answers((Ipv6Addr::LOCALHOST, port).into()))
}
