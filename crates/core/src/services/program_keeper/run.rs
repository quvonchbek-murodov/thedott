use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};

use super::{Answer, PREFIX, Request, bytes, descriptor, file, limit, receive, send};

/// How much of what a program prints is kept. The app shows no more than its last lines anyway.
const MOST_OUTPUT: usize = 8 * 1024 * 1024;

struct Program {
    number: usize,
    terminal: OwnedFd,
    state: Vec<u8>,
    output: Vec<u8>,
    is_cut: bool,
    has_ended: bool,
}

/// Keeps programs until the app takes them back. Returns the status to exit with.
pub fn run(arguments: &[String]) -> i32 {
    let Some(name) = arguments.first().filter(|name| name.starts_with(PREFIX) && !name.contains('/')) else {
        return 2;
    };
    // SAFETY: both only change this process. Nobody else may connect, and the end of a login shell is no reason to stop.
    unsafe {
        libc::umask(0o077);
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    let Ok(listener) = UnixListener::bind(file(name)) else { return 1 };
    // Whoever started this may have gone, and then nothing arrives here and it ends.
    let _ = io::stdout().write_all(b"ready\n").and_then(|()| io::stdout().flush());
    let mut programs = Vec::new();
    keep(&listener, &mut programs);
    // It is of no use to anybody now.
    let _ = std::fs::remove_file(file(name));
    0
}

fn keep(listener: &UnixListener, programs: &mut Vec<Program>) {
    let mut had_programs = false;
    let mut number = 0;
    loop {
        // The app has crashed if nothing comes at first.
        let patience = if had_programs { -1 } else { 30_000 };
        let mut waiting = vec![libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        waiting.extend(programs.iter().filter(|program| !program.has_ended).map(|program| libc::pollfd {
            fd: program.terminal.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }));
        // SAFETY: the list has as many entries as said.
        let count = unsafe { libc::poll(waiting.as_mut_ptr(), waiting.len() as libc::nfds_t, patience) };
        if count == 0 || (count < 0 && io::Error::last_os_error().kind() != ErrorKind::Interrupted) {
            return;
        }
        let is_ready = |file: i32| waiting.iter().any(|waiting| waiting.fd == file && waiting.revents != 0);
        for program in programs.iter_mut().filter(|program| !program.has_ended) {
            if is_ready(program.terminal.as_raw_fd()) {
                program.read();
            }
        }
        if !is_ready(listener.as_raw_fd()) {
            continue;
        }
        let Ok((mut socket, _)) = listener.accept() else { continue };
        // Fails if the other side has closed already, as it does after `End`. Then nothing here can wait for it.
        let _ = limit(&socket);
        // Whoever breaks off gets nothing, and the program stays here.
        match receive(&mut socket) {
            Ok(Request::Keep { state }) => {
                number += 1;
                if let Ok(program) = accept(&mut socket, number, state) {
                    programs.push(program);
                    had_programs = true;
                }
            }
            Ok(Request::Take { number }) => {
                let Some(index) = programs.iter().position(|program| program.number == number) else { continue };
                if programs[index].give(&mut socket).is_ok() {
                    programs.remove(index);
                }
            }
            // Closing their terminals ends them.
            Ok(Request::End) => return,
            Err(_) => {}
        }
        if had_programs && programs.is_empty() {
            return;
        }
    }
}

fn accept(socket: &mut UnixStream, number: usize, state: u64) -> io::Result<Program> {
    let terminal = descriptor::receive(socket)?;
    let state = bytes(socket, state)?;
    send(socket, &Answer { number, state: 0, output: 0, is_cut: false })?;
    Ok(Program { number, terminal, state, output: Vec::new(), is_cut: false, has_ended: false })
}

impl Program {
    /// Only call this when there is something to read.
    fn read(&mut self) {
        let mut part = [0u8; 64 * 1024];
        // SAFETY: the place is as large as said.
        let count = unsafe { libc::read(self.terminal.as_raw_fd(), part.as_mut_ptr().cast(), part.len()) };
        match usize::try_from(count) {
            Ok(0) => self.has_ended = true,
            Ok(count) => self.output.extend_from_slice(&part[..count]),
            Err(_) => self.has_ended = io::Error::last_os_error().kind() != ErrorKind::Interrupted,
        }
        if self.output.len() > MOST_OUTPUT {
            // Half of it, so that this isn’t done for every line, and from the start of a line.
            let half = MOST_OUTPUT / 2;
            let start = self.output[half..].iter().position(|byte| *byte == b'\n').map_or(half, |end| half + end + 1);
            self.output.drain(..start);
            self.is_cut = true;
        }
    }

    fn give(&self, socket: &mut UnixStream) -> io::Result<()> {
        let (state, output) = (self.state.len() as u64, self.output.len() as u64);
        send(socket, &Answer { number: self.number, state, output, is_cut: self.is_cut })?;
        descriptor::send(socket, &self.terminal)?;
        socket.write_all(&self.state)?;
        socket.write_all(&self.output)?;
        // The app has it now.
        socket.read_exact(&mut [0])
    }
}
