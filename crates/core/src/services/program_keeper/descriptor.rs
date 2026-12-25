use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::ptr::null_mut;

/// Room for the one number that comes along, aligned as the system wants it.
type Extra = [u64; 4];

/// Gives the process on the other side its own hold of an open file.
pub(super) fn send(socket: &UnixStream, file: &OwnedFd) -> io::Result<()> {
    let mut extra = Extra::default();
    with_message(&mut extra, |message| {
        // SAFETY: `extra` has room for this header and one number, and the message points to it.
        let sent = unsafe {
            let header = libc::CMSG_FIRSTHDR(message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32);
            libc::CMSG_DATA(header).cast::<RawFd>().write_unaligned(file.as_raw_fd());
            libc::sendmsg(socket.as_raw_fd(), message, 0)
        };
        if sent == 1 { Ok(()) } else { Err(io::Error::last_os_error()) }
    })
}

pub(super) fn receive(socket: &UnixStream) -> io::Result<OwnedFd> {
    let mut extra = Extra::default();
    with_message(&mut extra, |message| {
        // SAFETY: the message points to places that live longer than the call.
        let received = unsafe { libc::recvmsg(socket.as_raw_fd(), message, 0) };
        if received < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the system has filled in the header, if there is one, and a number that now belongs to this process.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(message);
            let has_file = !header.is_null()
                && (*header).cmsg_level == libc::SOL_SOCKET
                && (*header).cmsg_type == libc::SCM_RIGHTS
                && (*header).cmsg_len >= libc::CMSG_LEN(size_of::<RawFd>() as u32);
            if received == 0 || !has_file {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let file = OwnedFd::from_raw_fd(libc::CMSG_DATA(header).cast::<RawFd>().read_unaligned());
            // Programs that are started later must not hold it too.
            libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
            Ok(file)
        }
    })
}

/// A message of one byte, because a file can’t come alone.
fn with_message<T>(extra: &mut Extra, use_it: impl FnOnce(&mut libc::msghdr) -> T) -> T {
    let mut byte = 0u8;
    let mut part = libc::iovec { iov_base: (&raw mut byte).cast(), iov_len: 1 };
    // SAFETY: this only calculates.
    let room = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) };
    let mut message = libc::msghdr {
        msg_name: null_mut(),
        msg_namelen: 0,
        msg_iov: &raw mut part,
        msg_iovlen: 1,
        msg_control: extra.as_mut_ptr().cast(),
        msg_controllen: room,
        msg_flags: 0,
    };
    use_it(&mut message)
}
