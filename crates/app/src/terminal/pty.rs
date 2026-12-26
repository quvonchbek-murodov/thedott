use std::fs::File;
use std::io::{self, ErrorKind, PipeReader, Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use portable_pty::PtySize;

/// The app’s side of a terminal, and the program that runs in it.
pub struct Pty {
    file: File,
    /// `None` if the app didn’t start it.
    process: Option<i32>,
}

/// What happened next in a terminal.
pub enum Next {
    /// So much was read.
    Output(usize),
    /// The time was up before.
    Late,
    /// Nobody wants to know any more.
    Stopped,
    /// The program has ended.
    Ended,
}

impl Pty {
    pub fn new(terminal: OwnedFd) -> Self {
        Self { file: terminal.into(), process: None }
    }

    /// Its own hold of a terminal that is open. `process` runs in there.
    pub fn copy(descriptor: RawFd, process: Option<u32>) -> io::Result<Self> {
        // SAFETY: the caller has it open during this call.
        let terminal = unsafe { BorrowedFd::borrow_raw(descriptor) }.try_clone_to_owned()?;
        Ok(Self { file: terminal.into(), process: process.and_then(|process| process.try_into().ok()) })
    }

    /// Another hold of the terminal, with which the program goes on.
    pub fn keep(&self) -> io::Result<OwnedFd> {
        Ok(self.file.try_clone()?.into())
    }

    /// Waits for output, but not longer than until `deadline` or until something is written to `stopped`.
    pub fn next(&self, stopped: &PipeReader, deadline: Option<Instant>, buffer: &mut [u8]) -> Next {
        loop {
            let patience = deadline.map_or(-1, |deadline| {
                deadline.saturating_duration_since(Instant::now()).as_millis().min(10_000) as i32 + 1
            });
            let mut waiting = [self.file.as_raw_fd(), stopped.as_raw_fd()].map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            // SAFETY: the list has two entries for the length of the call.
            match unsafe { libc::poll(waiting.as_mut_ptr(), 2, patience) } {
                0 => return Next::Late,
                1.. if waiting[1].revents != 0 => return Next::Stopped,
                _ => {}
            }
            if waiting[0].revents == 0 {
                continue;
            }
            match (&self.file).read(buffer) {
                Ok(0) => return Next::Ended,
                Ok(count) => return Next::Output(count),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Next::Ended,
            }
        }
    }

    /// Waits a little, and tells whether something was written to `stopped`.
    pub fn is_stopped(stopped: &PipeReader, patience: Duration) -> bool {
        let mut waiting = libc::pollfd { fd: stopped.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: there is one entry for the length of the call.
        unsafe { libc::poll(&raw mut waiting, 1, patience.as_millis() as i32) > 0 }
    }

    /// The number of the process in front, which is the shell while it waits.
    pub fn front_process(&self) -> Option<i32> {
        // SAFETY: this only asks about an open file.
        Some(unsafe { libc::tcgetpgrp(self.file.as_raw_fd()) }).filter(|process| *process > 0)
    }

    pub fn resize(&self, size: PtySize) -> io::Result<()> {
        let size = libc::winsize {
            ws_row: size.rows,
            ws_col: size.cols,
            ws_xpixel: size.pixel_width,
            ws_ypixel: size.pixel_height,
        };
        // SAFETY: the size is there for the length of the call.
        match unsafe { libc::ioctl(self.file.as_raw_fd(), libc::TIOCSWINSZ, &raw const size) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// Tells the program that its terminal is closed. The system does so too, once nobody holds the terminal any more.
    pub fn end(&self) {
        // A minus stands for all processes of a command.
        let process = self.process.or_else(|| self.front_process().map(|process| -process));
        if let Some(process) = process {
            // SAFETY: this only sends a signal. It fails only if the program has already ended.
            unsafe { libc::kill(process, libc::SIGHUP) };
        }
    }
}

impl Write for &Pty {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        (&self.file).write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
