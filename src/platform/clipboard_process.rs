use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::{read_limited_reader, LimitedRead};

pub(super) fn read(command: Command, limit: usize, deadline: Instant) -> io::Result<Vec<u8>> {
    run(command, Stdio::null(), Stdio::piped(), deadline, |child| {
        let stdout = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
        match read_limited_reader(DeadlinePipe::new(stdout, deadline)?, limit)? {
            LimitedRead::Empty => Ok(Vec::new()),
            LimitedRead::Complete(bytes) => Ok(bytes),
            LimitedRead::Oversized => Err(io::ErrorKind::FileTooLarge.into()),
        }
    })
}

pub(super) fn write(command: Command, bytes: &[u8], deadline: Instant) -> io::Result<()> {
    run(command, Stdio::piped(), Stdio::null(), deadline, |child| {
        let stdin = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        DeadlinePipe::new(stdin, deadline)?.write_all(bytes)
    })
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    let duration = deadline.saturating_duration_since(Instant::now());
    if duration.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(duration)
}

fn run<T>(
    mut command: Command,
    stdin: Stdio,
    stdout: Stdio,
    deadline: Instant,
    transfer: impl FnOnce(&mut Child) -> io::Result<T>,
) -> io::Result<T> {
    remaining(deadline)?;
    let mut child = command
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;

    let result = transfer(&mut child).and_then(|output| loop {
        let time_left = remaining(deadline)?;
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(output)
            } else {
                Err(io::Error::other("clipboard helper exited unsuccessfully"))
            };
        }
        std::thread::sleep(time_left.min(Duration::from_millis(5)));
    });

    if result.is_err() {
        // A wrapper can leave another process holding a pipe. On success the
        // clipboard owner may intentionally keep serving the copied selection.
        // SAFETY: this group was created for the helper by this process.
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

struct DeadlinePipe<T> {
    pipe: T,
    deadline: Instant,
}

impl<T: AsRawFd> DeadlinePipe<T> {
    fn new(pipe: T, deadline: Instant) -> io::Result<Self> {
        let fd = pipe.as_raw_fd();
        // SAFETY: the pipe owns this descriptor for both fcntl calls.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: F_SETFL expects an integer flag argument.
        if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { pipe, deadline })
    }

    fn transfer<R>(
        &mut self,
        events: libc::c_short,
        mut io: impl FnMut(&mut T) -> io::Result<R>,
    ) -> io::Result<R> {
        let mut poll_fd = libc::pollfd {
            fd: self.pipe.as_raw_fd(),
            events,
            revents: 0,
        };
        loop {
            remaining(self.deadline)?;
            match io(&mut self.pipe) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                result => return result,
            }

            let timeout = remaining(self.deadline)?
                .as_millis()
                .clamp(1, libc::c_int::MAX as u128) as libc::c_int;
            // SAFETY: poll_fd is one initialized descriptor, valid for the call.
            if unsafe { libc::poll(&mut poll_fd, 1, timeout) } < 0 {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
    }
}

impl<T: AsRawFd + Read> Read for DeadlinePipe<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.transfer(libc::POLLIN, |pipe| pipe.read(buffer))
    }
}

impl<T: AsRawFd + Write> Write for DeadlinePipe<T> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.transfer(libc::POLLOUT, |pipe| pipe.write(buffer))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.pipe.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    fn assert_short_timeout(started: Instant, error: io::Error) {
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "clipboard helper blocked for {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn clipboard_deadline_bounds_a_blocked_read_with_inherited_stdout() {
        let started = Instant::now();
        let error = read(
            shell("printf image; sleep 2 &"),
            16,
            started + Duration::from_millis(200),
        )
        .unwrap_err();
        assert_short_timeout(started, error);
    }

    #[test]
    fn clipboard_deadline_bounds_a_blocked_write() {
        let bytes = vec![b'x'; 1024 * 1024];
        let started = Instant::now();
        let error = write(
            shell("sleep 2; cat >/dev/null"),
            &bytes,
            started + Duration::from_millis(200),
        )
        .unwrap_err();
        assert_short_timeout(started, error);
    }

    #[test]
    fn clipboard_deadline_bounds_exit_and_reaps_the_child() {
        let mut pid = 0;
        let started = Instant::now();
        let error = run(
            shell("exec sleep 2"),
            Stdio::null(),
            Stdio::null(),
            started + Duration::from_millis(200),
            |child| {
                pid = child.id() as libc::pid_t;
                Ok(())
            },
        )
        .unwrap_err();
        assert_short_timeout(started, error);
        assert!(pid > 0);
        // SAFETY: a null status pointer is allowed, and the PID is our test child.
        assert_eq!(
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    #[test]
    fn clipboard_helpers_transfer_valid_bytes_within_the_deadline() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let bytes = read(shell("printf image"), 5, deadline).unwrap();
        assert_eq!(bytes, b"image");
        assert!(write(shell("test \"$(cat)\" = image"), &bytes, deadline).is_ok());
    }

    #[test]
    fn clipboard_helper_rejects_oversized_output() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let error = read(shell("printf oversized; exec sleep 2"), 4, deadline).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    }
}
