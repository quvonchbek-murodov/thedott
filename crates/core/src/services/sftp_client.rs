use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use crate::services::file_service::FileError;

type Result<T> = std::result::Result<T, FileError>;

const CHUNK: usize = 32 * 1024;
/// Requests sent before waiting for the first reply.
const WINDOW: usize = 16;
/// Request id used for the version handshake, which carries none on the wire.
const HANDSHAKE: u32 = 0;
/// What servers call it when they can copy from one open file to another, as OpenSSH does since 9.0.
const COPY: &str = "copy-data";
/// Marks file attributes that include the size.
const HAS_SIZE: u32 = 0x1;
/// Marks file attributes that include permissions.
const HAS_PERMISSIONS: u32 = 0x4;
/// The same for the owner and the group.
const HAS_OWNER: u32 = 0x2;

pub(crate) mod status {
    pub const OK: u32 = 0;
    pub const END_OF_FILE: u32 = 1;
    pub const NO_SUCH_FILE: u32 = 2;
    pub const PERMISSION_DENIED: u32 = 3;
    pub const FAILURE: u32 = 4;
    pub const UNSUPPORTED: u32 = 8;
}

mod kind {
    pub const INIT: u8 = 1;
    pub const VERSION: u8 = 2;
    pub const OPEN: u8 = 3;
    pub const CLOSE: u8 = 4;
    pub const READ: u8 = 5;
    pub const WRITE: u8 = 6;
    pub const SETSTAT: u8 = 9;
    pub const FSETSTAT: u8 = 10;
    pub const OPENDIR: u8 = 11;
    pub const READDIR: u8 = 12;
    pub const REMOVE: u8 = 13;
    pub const MKDIR: u8 = 14;
    pub const RMDIR: u8 = 15;
    pub const REALPATH: u8 = 16;
    pub const STAT: u8 = 17;
    pub const RENAME: u8 = 18;
    pub const STATUS: u8 = 101;
    pub const HANDLE: u8 = 102;
    pub const DATA: u8 = 103;
    pub const NAME: u8 = 104;
    pub const ATTRS: u8 = 105;
    pub const EXTENDED: u8 = 200;
}

pub(crate) struct OpenFlags;

impl OpenFlags {
    pub const READ: u32 = 0x01;
    pub const WRITE: u32 = 0x02;
    pub const CREATE: u32 = 0x08;
    pub const TRUNCATE: u32 = 0x10;
    pub const EXCLUSIVE: u32 = 0x20;
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Attributes {
    pub size: u64,
    pub permissions: u32,
    /// The numbers of the user and the group.
    pub owner: Option<(u32, u32)>,
    pub modified: u32,
}

impl Attributes {
    pub fn is_directory(&self) -> bool {
        self.permissions & 0o170000 == 0o040000
    }

    pub fn is_file(&self) -> bool {
        self.permissions & 0o170000 == 0o100000
    }

    /// Such as a pipe or a socket, where nothing can be copied and opening may wait forever.
    pub fn is_special(&self) -> bool {
        // 0 means that the server left the kind out.
        self.permissions & 0o170000 != 0 && !self.is_directory() && !self.is_file() && !self.is_symlink()
    }

    pub fn is_symlink(&self) -> bool {
        self.permissions & 0o170000 == 0o120000
    }
}

pub(crate) struct Entry {
    pub name: String,
    pub attributes: Attributes,
}

struct Reply {
    kind: u8,
    body: PacketReader,
}

/// Some servers accept the login but never answer.
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(20);

#[derive(Default)]
struct State {
    pending: HashMap<u32, Sender<Reply>>,
    last_id: u32,
    is_closed: bool,
}

struct Shared {
    state: Mutex<State>,
    input: Mutex<ChildStdin>,
    process: Mutex<Child>,
}

/// A request that has been sent. Its reply arrives on a background thread.
struct Request {
    reply: Receiver<Reply>,
    expected: u8,
}

/// A client for SFTP version 3, the version OpenSSH speaks, over a running `ssh -s … sftp`.
/// https://datatracker.ietf.org/doc/html/draft-ietf-secsh-filexfer-02
pub(crate) struct SftpClient {
    shared: Arc<Shared>,
    can_copy: bool,
}

impl SftpClient {
    /// `command` must have its input and output piped.
    pub fn start(mut command: Command) -> Result<Self> {
        let mut process = command.spawn()?;
        let (Some(input), Some(mut output)) = (process.stdin.take(), process.stdout.take()) else {
            return Err(FileError::Disconnected);
        };
        let shared =
            Arc::new(Shared { state: Mutex::default(), input: Mutex::new(input), process: Mutex::new(process) });
        let mut client = Self { shared: shared.clone(), can_copy: false };
        thread::Builder::new().name("sftp".into()).spawn(move || {
            while let Some(packet) = read_packet(&mut output) {
                if shared.deliver(packet).is_err() {
                    break;
                }
            }
            shared.shut_down();
        })?;

        let mut hello = PacketWriter::new(kind::INIT);
        hello.uint32(3);
        let [request] = client.shared.send([(HANDSHAKE, hello)], kind::VERSION)?;
        match request.reply.recv_timeout(HANDSHAKE_LIMIT) {
            Ok(reply) if reply.kind == kind::VERSION => {
                client.can_copy = reply.body.has_extension(COPY);
                Ok(client)
            }
            _ => Err(FileError::Message("The server didn’t start file access.".into())),
        }
    }

    pub fn shut_down(&self) {
        self.shared.shut_down();
    }

    pub fn real_path(&self, path: &str) -> Result<String> {
        let mut reply = self.request(kind::REALPATH, kind::NAME, |packet| packet.string(path))?.wait()?;
        if reply.uint32()? == 0 {
            return Err(FileError::Malformed);
        }
        reply.string()
    }

    pub fn attributes(&self, path: &str) -> Result<Attributes> {
        self.request(kind::STAT, kind::ATTRS, |packet| packet.string(path))?.wait()?.attributes()
    }

    /// The attributes of each path, or `None` for one that can't be read.
    pub fn all_attributes(&self, paths: &[&str]) -> Result<Vec<Option<Attributes>>> {
        let mut found = Vec::with_capacity(paths.len());
        for paths in paths.chunks(WINDOW) {
            let requests = paths
                .iter()
                .map(|path| self.request(kind::STAT, kind::ATTRS, |packet| packet.string(path)))
                .collect::<Result<Vec<_>>>()?;
            found.extend(
                requests.into_iter().map(|request| request.wait().and_then(|mut reply| reply.attributes()).ok()),
            );
        }
        Ok(found)
    }

    pub fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let handle = self.request(kind::OPENDIR, kind::HANDLE, |packet| packet.string(path))?.wait()?.data()?;
        self.closing(&handle, || {
            let mut entries = Vec::new();
            loop {
                let mut reply = match self.request(kind::READDIR, kind::NAME, |packet| packet.data(&handle))?.wait() {
                    Err(FileError::Status { code: status::END_OF_FILE, .. }) => return Ok(entries),
                    reply => reply?,
                };
                for _ in 0..reply.uint32()? {
                    let name = reply.string()?;
                    reply.data()?;
                    let attributes = reply.attributes()?;
                    // A name with a slash could place a downloaded file outside the chosen folder.
                    if name != "." && name != ".." && !name.contains('/') {
                        entries.push(Entry { name, attributes });
                    }
                }
            }
        })
    }

    /// Reads until end of file, or fails once more than `limit` bytes arrive.
    pub fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>> {
        let mut contents = Vec::new();
        self.read_chunks(path, |data| {
            contents.extend_from_slice(data);
            if contents.len() > limit { Err(FileError::TooLarge) } else { Ok(()) }
        })?;
        Ok(contents)
    }

    /// Reads until end of file, passing on the contents piece by piece.
    pub fn read_chunks(&self, path: &str, mut receive: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let handle = self.open(path, OpenFlags::READ, None)?;
        self.closing(&handle, || {
            let mut position = 0;
            loop {
                let start = position;
                let requests = (0..WINDOW)
                    .map(|index| {
                        self.request(kind::READ, kind::DATA, |packet| {
                            packet.data(&handle);
                            packet.uint64(start + (index * CHUNK) as u64);
                            packet.uint32(CHUNK as u32);
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                for request in requests {
                    let data = match request.wait() {
                        Err(FileError::Status { code: status::END_OF_FILE, .. }) => return Ok(()),
                        reply => reply?.data()?,
                    };
                    position += data.len() as u64;
                    receive(&data)?;
                    // A short read leaves a gap before the next chunk, so ask again from here.
                    if data.len() < CHUNK {
                        break;
                    }
                }
            }
        })
    }

    /// Overwrites the file in place, which keeps its owner, permissions and links.
    /// `permissions` are for a file this creates.
    pub fn write(&self, path: &str, contents: &mut dyn Read, flags: u32, permissions: Option<u32>) -> Result<()> {
        let handle = self.open(path, flags, permissions)?;
        self.closing(&handle, || {
            let mut start = 0;
            let mut window = Vec::with_capacity(CHUNK * WINDOW);
            loop {
                window.clear();
                Read::take(&mut *contents, (CHUNK * WINDOW) as u64).read_to_end(&mut window)?;
                if window.is_empty() {
                    return Ok(());
                }
                let requests = window
                    .chunks(CHUNK)
                    .enumerate()
                    .map(|(index, chunk)| {
                        self.request(kind::WRITE, kind::STATUS, |packet| {
                            packet.data(&handle);
                            packet.uint64(start + (index * CHUNK) as u64);
                            packet.data(chunk);
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                for request in requests {
                    request.wait()?;
                }
                start += window.len() as u64;
            }
        })
    }

    /// Whether the server can copy by itself.
    pub fn can_copy(&self) -> bool {
        self.can_copy
    }

    /// Whether the user may change the contents of a file.
    pub fn can_write(&self, path: &str) -> bool {
        self.open(path, OpenFlags::WRITE, None).and_then(|file| self.closing(&file, || Ok(()))).is_ok()
    }

    /// Overwrites a file in place with the `size` bytes of another one on the server. Both steps are sent together, so the
    /// server goes on with them if the connection is lost.
    pub fn overwrite(&self, path: &str, source: &str, size: u64) -> Result<()> {
        let from = self.open(source, OpenFlags::READ, None)?;
        self.closing(&from, || {
            let to = self.open(path, OpenFlags::WRITE, None)?;
            self.closing(&to, || {
                let copying = self.packet(kind::EXTENDED, |packet| {
                    packet.string(COPY);
                    packet.data(&from);
                    packet.uint64(0);
                    packet.uint64(size);
                    packet.data(&to);
                    packet.uint64(0);
                });
                let ending = self.packet(kind::FSETSTAT, |packet| {
                    packet.data(&to);
                    packet.uint32(HAS_SIZE);
                    packet.uint64(size);
                });
                let [copying, ending] = self.shared.send([copying, ending], kind::STATUS)?;
                copying.wait().and(ending.wait()).map(drop)
            })
        })
    }

    pub fn make_directory(&self, path: &str) -> Result<()> {
        self.command(kind::MKDIR, |packet| {
            packet.string(path);
            packet.uint32(0);
        })
    }

    pub fn rename(&self, path: &str, destination: &str) -> Result<()> {
        self.command(kind::RENAME, |packet| {
            packet.string(path);
            packet.string(destination);
        })
    }

    /// Moves a file, replacing the one at `destination`.
    pub fn replace(&self, path: &str, destination: &str) -> Result<()> {
        // The standard rename refuses to replace a file, so OpenSSH offers this one.
        let result = self.command(kind::EXTENDED, |packet| {
            packet.string("posix-rename@openssh.com");
            packet.string(path);
            packet.string(destination);
        });
        match result {
            Err(FileError::Status { code: status::UNSUPPORTED, .. }) => {
                let old = format!("{path}.old");
                let has_old = self.rename(destination, &old).is_ok();
                let result = self.rename(path, destination);
                if has_old {
                    // The old file goes back if the new one can’t take its place.
                    let _ = if result.is_ok() { self.remove_file(&old) } else { self.rename(&old, destination) };
                }
                result
            }
            result => result,
        }
    }

    pub fn set_permissions(&self, path: &str, permissions: u32) -> Result<()> {
        self.command(kind::SETSTAT, |packet| {
            packet.string(path);
            packet.uint32(HAS_PERMISSIONS);
            packet.uint32(permissions);
        })
    }

    pub fn set_owner(&self, path: &str, (user, group): (u32, u32)) -> Result<()> {
        self.command(kind::SETSTAT, |packet| {
            packet.string(path);
            packet.uint32(HAS_OWNER);
            packet.uint32(user);
            packet.uint32(group);
        })
    }

    pub fn remove_file(&self, path: &str) -> Result<()> {
        self.command(kind::REMOVE, |packet| packet.string(path))
    }

    pub fn remove_directory(&self, path: &str) -> Result<()> {
        self.command(kind::RMDIR, |packet| packet.string(path))
    }

    fn open(&self, path: &str, flags: u32, permissions: Option<u32>) -> Result<Vec<u8>> {
        self.request(kind::OPEN, kind::HANDLE, |packet| {
            packet.string(path);
            packet.uint32(flags);
            match permissions {
                Some(permissions) => {
                    packet.uint32(HAS_PERMISSIONS);
                    packet.uint32(permissions);
                }
                None => packet.uint32(0),
            }
        })?
        .wait()?
        .data()
    }

    /// Runs `body`, then closes the handle. A close error counts: a full disk can show up only there.
    fn closing<T>(&self, handle: &[u8], body: impl FnOnce() -> Result<T>) -> Result<T> {
        let result = body();
        let closed = self.command(kind::CLOSE, |packet| packet.data(handle));
        result.and_then(|value| closed.map(|()| value))
    }

    fn command(&self, kind: u8, fill: impl FnOnce(&mut PacketWriter)) -> Result<()> {
        self.request(kind, kind::STATUS, fill)?.wait().map(drop)
    }

    fn request(&self, kind: u8, expected: u8, fill: impl FnOnce(&mut PacketWriter)) -> Result<Request> {
        let [request] = self.shared.send([self.packet(kind, fill)], expected)?;
        Ok(request)
    }

    /// Makes a request with a new id.
    fn packet(&self, kind: u8, fill: impl FnOnce(&mut PacketWriter)) -> (u32, PacketWriter) {
        let id = {
            let mut state = lock(&self.shared.state);
            state.last_id = state.last_id.checked_add(1).unwrap_or(HANDSHAKE + 1);
            state.last_id
        };
        let mut packet = PacketWriter::new(kind);
        packet.uint32(id);
        fill(&mut packet);
        (id, packet)
    }
}

impl Drop for SftpClient {
    fn drop(&mut self) {
        self.shared.shut_down();
    }
}

impl Request {
    fn wait(self) -> Result<PacketReader> {
        // The sender is dropped without a reply when the connection ends.
        let mut reply = self.reply.recv().map_err(|_| FileError::Disconnected)?;
        if reply.kind == kind::STATUS {
            let code = reply.body.uint32()?;
            if code == status::OK && self.expected == kind::STATUS {
                return Ok(reply.body);
            }
            return Err(FileError::Status { code, message: reply.body.string().unwrap_or_default() });
        }
        if reply.kind == self.expected { Ok(reply.body) } else { Err(FileError::Malformed) }
    }
}

impl Shared {
    /// Sends all of the packets with one write.
    fn send<const N: usize>(&self, packets: [(u32, PacketWriter); N], expected: u8) -> Result<[Request; N]> {
        let mut frames = Vec::new();
        let requests = {
            let mut state = lock(&self.state);
            if state.is_closed {
                return Err(FileError::Disconnected);
            }
            packets.map(|(id, packet)| {
                let (sender, reply) = channel();
                state.pending.insert(id, sender);
                frames.extend(packet.framed());
                Request { reply, expected }
            })
        };
        let written = lock(&self.input).write_all(&frames);
        if written.is_err() {
            self.shut_down();
            return Err(FileError::Disconnected);
        }
        Ok(requests)
    }

    fn deliver(&self, packet: Vec<u8>) -> Result<()> {
        let mut body = PacketReader { bytes: packet, position: 0 };
        let kind = body.byte()?;
        let id = if kind == kind::VERSION { HANDSHAKE } else { body.uint32()? };
        if let Some(sender) = lock(&self.state).pending.remove(&id) {
            // Whoever asked may have given up, for example after an earlier chunk failed.
            let _ = sender.send(Reply { kind, body });
        }
        Ok(())
    }

    fn shut_down(&self) {
        {
            let mut state = lock(&self.state);
            state.pending.clear();
            if std::mem::replace(&mut state.is_closed, true) {
                return;
            }
        }
        let mut process = lock(&self.process);
        let _ = process.kill();
        let _ = process.wait();
    }
}

/// Every update to the guarded values is complete before it can panic, so a poisoned lock is still usable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read_packet(output: &mut impl Read) -> Option<Vec<u8>> {
    let mut header = [0; 4];
    output.read_exact(&mut header).ok()?;
    let length = u32::from_be_bytes(header) as usize;
    // OpenSSH never sends more than 256 KB; anything larger is not SFTP.
    if !(1..=1_048_576).contains(&length) {
        return None;
    }
    let mut packet = vec![0; length];
    output.read_exact(&mut packet).ok()?;
    Some(packet)
}

struct PacketWriter {
    /// Starts with room for the length.
    bytes: Vec<u8>,
}

impl PacketWriter {
    fn new(kind: u8) -> Self {
        Self { bytes: vec![0, 0, 0, 0, kind] }
    }

    fn framed(mut self) -> Vec<u8> {
        let length = (self.bytes.len() - 4) as u32;
        self.bytes[..4].copy_from_slice(&length.to_be_bytes());
        self.bytes
    }

    fn uint32(&mut self, value: u32) {
        self.bytes.extend(value.to_be_bytes());
    }

    fn uint64(&mut self, value: u64) {
        self.bytes.extend(value.to_be_bytes());
    }

    fn data(&mut self, value: &[u8]) {
        self.uint32(value.len() as u32);
        self.bytes.extend_from_slice(value);
    }

    fn string(&mut self, value: &str) {
        self.data(value.as_bytes());
    }
}

struct PacketReader {
    bytes: Vec<u8>,
    position: usize,
}

impl PacketReader {
    fn take(&mut self, count: usize) -> Result<&[u8]> {
        let end =
            self.position.checked_add(count).filter(|end| *end <= self.bytes.len()).ok_or(FileError::Malformed)?;
        let start = std::mem::replace(&mut self.position, end);
        Ok(&self.bytes[start..end])
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| FileError::Malformed)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn uint32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    fn uint64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    fn data(&mut self) -> Result<Vec<u8>> {
        let count = self.uint32()? as usize;
        Ok(self.take(count)?.to_vec())
    }

    fn string(&mut self) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.data()?).into_owned())
    }

    /// Looks through what the server says beside its version.
    fn has_extension(mut self, wanted: &str) -> bool {
        let _version = self.uint32();
        while let Ok(name) = self.string() {
            if name == wanted {
                return true;
            }
            // Its version.
            let _ = self.data();
        }
        false
    }

    fn attributes(&mut self) -> Result<Attributes> {
        let mut result = Attributes::default();
        let flags = self.uint32()?;
        if flags & HAS_SIZE != 0 {
            result.size = self.uint64()?;
        }
        if flags & HAS_OWNER != 0 {
            result.owner = Some((self.uint32()?, self.uint32()?));
        }
        if flags & HAS_PERMISSIONS != 0 {
            result.permissions = self.uint32()?;
        }
        if flags & 0x8 != 0 {
            self.uint32()?;
            result.modified = self.uint32()?;
        }
        if flags & 0x8000_0000 != 0 {
            for _ in 0..self.uint32()? {
                self.data()?;
                self.data()?;
            }
        }
        Ok(result)
    }
}
