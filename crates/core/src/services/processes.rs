use std::ffi::{CStr, OsStr, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Command;

/// The most that the system gives a program.
const ARGUMENTS_LIMIT: usize = 1024 * 1024;
/// `PROC_FLAG_CONTROLT` in `sys/proc_info.h`.
const HAS_TERMINAL: u32 = 0x80;

/// Something that runs on this Mac.
pub(super) struct Running {
    pub name: String,
    /// The command that it belongs to, by the number of its first process.
    pub group: i32,
    /// What started it, or 1 if that has ended.
    pub parent: i32,
    /// In seconds since 1970.
    pub started: i64,
    /// Whether it can still be reached in a terminal.
    pub has_terminal: bool,
}

/// A command that this thread is going to start. In the background, macOS blocks nearly all signals, and what is started
/// there takes that over: it could be ended neither by `kill` in a script nor by this app.
pub(super) fn command(program: impl AsRef<OsStr>) -> Command {
    // SAFETY: An empty set is valid, and this only changes what the current thread blocks.
    unsafe {
        let mut none = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::pthread_sigmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
    }
    Command::new(program)
}

/// `None` if there is no such process, or it is another user’s.
pub(super) fn running(process: i32) -> Option<Running> {
    let info: libc::proc_bsdinfo = ask(process, libc::PROC_PIDTBSDINFO)?;
    // SAFETY: The system puts a zero at the end of the name, and the last place is always zero otherwise.
    let name = unsafe { CStr::from_ptr(info.pbi_comm.as_ptr()) }.to_string_lossy().into_owned();
    Some(Running {
        name,
        group: i32::try_from(info.pbi_pgid).ok()?,
        parent: i32::try_from(info.pbi_ppid).ok()?,
        started: i64::try_from(info.pbi_start_tvsec).ok()?,
        has_terminal: info.pbi_flags & HAS_TERMINAL != 0,
    })
}

/// What Activity Monitor shows as its memory, in bytes.
pub(super) fn memory(process: i32) -> Option<u64> {
    // SAFETY: The answer is plain numbers, for which all zeros is valid, and it is of the kind that is asked for.
    unsafe {
        let mut answer: libc::rusage_info_v4 = std::mem::zeroed();
        let status = libc::proc_pid_rusage(process, libc::RUSAGE_INFO_V4, (&raw mut answer).cast());
        (status == 0).then_some(answer.ri_phys_footprint)
    }
}

/// The file of the program that runs, without links.
pub(super) fn program(process: i32) -> Option<PathBuf> {
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: The place for the answer is as large as said.
    let length = unsafe { libc::proc_pidpath(process, path.as_mut_ptr().cast(), path.len() as u32) };
    path.truncate(usize::try_from(length).ok().filter(|length| *length > 0)?);
    Some(PathBuf::from(OsStr::from_bytes(&path)))
}

/// The folder that a process works in.
pub(super) fn folder(process: i32) -> Option<PathBuf> {
    let info: libc::proc_vnodepathinfo = ask(process, libc::PROC_PIDVNODEPATHINFO)?;
    let path = info.pvi_cdir.vip_path.as_ptr().cast();
    // SAFETY: The path is followed by zeros, because all of it was zero before and the system ends it with one.
    let path = unsafe { CStr::from_ptr(path) }.to_bytes();
    (!path.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(path)))
}

/// The command and its arguments. `None` if there is no such process, or it is another user’s.
pub(super) fn arguments(process: i32) -> Option<Vec<String>> {
    let mut question = [libc::CTL_KERN, libc::KERN_PROCARGS2, process];
    let mut answer = vec![0u8; ARGUMENTS_LIMIT];
    let mut size = answer.len();
    // SAFETY: The question has as many parts as said, and the place for the answer is as large as said.
    let status = unsafe {
        libc::sysctl(question.as_mut_ptr(), 3, answer.as_mut_ptr().cast(), &raw mut size, std::ptr::null_mut(), 0)
    };
    // First comes how many there are, then the path of the program, filled up with zeros. The environment comes last.
    let (count, rest) = answer.get(..size).filter(|_| status == 0)?.split_first_chunk::<4>()?;
    let path_end = rest.iter().position(|byte| *byte == 0)?;
    let start = path_end + rest[path_end..].iter().position(|byte| *byte != 0)?;
    let arguments = rest[start..].split(|byte| *byte == 0).take(usize::try_from(i32::from_ne_bytes(*count)).ok()?);
    Some(arguments.map(|argument| String::from_utf8_lossy(argument).into_owned()).collect())
}

pub(super) fn all() -> Vec<i32> {
    // Some may start between the two questions.
    // SAFETY: Without a place to write to, this only counts.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) }.max(0) as usize + 64;
    let mut processes = vec![0i32; count];
    let size = c_int::try_from(count * size_of::<i32>()).unwrap_or(0);
    // SAFETY: The place is as large as said.
    let found = unsafe { libc::proc_listallpids(processes.as_mut_ptr().cast::<c_void>(), size) };
    processes.truncate(found.max(0) as usize);
    processes
}

/// `T` has to be what the system answers this question with.
fn ask<T>(process: i32, question: c_int) -> Option<T> {
    let size = c_int::try_from(size_of::<T>()).ok()?;
    // SAFETY: The answers are plain numbers and letters, for which all zeros is valid, and the size is the right one.
    unsafe {
        let mut answer: T = std::mem::zeroed();
        let written = libc::proc_pidinfo(process, question, 0, (&raw mut answer).cast(), size);
        (written == size).then_some(answer)
    }
}
