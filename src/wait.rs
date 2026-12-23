use std::fmt;
use std::io;
use std::os::fd::BorrowedFd;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IdleEvent {
    Input,
    VmExited,
}

/// The end of the client connection is an input.
pub fn input_or_exit(client: BorrowedFd<'_>, vm: BorrowedFd<'_>) -> io::Result<IdleEvent> {
    let [exited, _input] = poll_until([readable(vm), readable(client)], None)?;

    // The exit first, or a client that always sends could delay the teardown.
    Ok(if exited {
        IdleEvent::VmExited
    } else {
        IdleEvent::Input
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CopyEvent {
    Exited,
    ClientClosed,
}

pub fn exit_or_close(process: BorrowedFd<'_>, client: BorrowedFd<'_>) -> io::Result<CopyEvent> {
    let [client_closed, _exited] = poll_until([closed(client), readable(process)], None)?;

    Ok(if client_closed {
        CopyEvent::ClientClosed
    } else {
        CopyEvent::Exited
    })
}

pub struct Vigil<'a> {
    pub process: BorrowedFd<'a>,
    pub client: BorrowedFd<'a>,
    pub deadline: Instant,
}

#[derive(Debug)]
pub enum Interruption {
    ProcessExited,
    ClientClosed,
    TimedOut,
    Poll(io::Error),
}

impl Vigil<'_> {
    pub fn until_readable(&self, socket: BorrowedFd<'_>) -> Result<(), Interruption> {
        let events = [
            closed(self.client),
            readable(self.process),
            readable(socket),
        ];
        let [client_closed, exited, socket_readable] =
            poll_until(events, Some(self.deadline)).map_err(Interruption::Poll)?;

        // A start without a client must fail, also if an answer arrives at the same time.
        if client_closed {
            Err(Interruption::ClientClosed)
        } else if exited {
            Err(Interruption::ProcessExited)
        } else if socket_readable {
            Ok(())
        } else {
            Err(Interruption::TimedOut)
        }
    }

    pub fn pause(&self, duration: Duration) -> Result<(), Interruption> {
        let end = self.deadline.min(Instant::now() + duration);
        let events = [closed(self.client), readable(self.process)];
        let [client_closed, exited] = poll_until(events, Some(end)).map_err(Interruption::Poll)?;

        if client_closed {
            Err(Interruption::ClientClosed)
        } else if exited {
            Err(Interruption::ProcessExited)
        } else if Instant::now() >= self.deadline {
            Err(Interruption::TimedOut)
        } else {
            Ok(())
        }
    }
}

impl fmt::Display for Interruption {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProcessExited => formatter.write_str("the VM process exited"),
            Self::ClientClosed => formatter.write_str("the client closed the connection"),
            Self::TimedOut => formatter.write_str("the start took too long"),
            Self::Poll(error) => write!(formatter, "poll: {error}"),
        }
    }
}

/// The pidfd of a process becomes readable when the process exits.
fn readable(fd: BorrowedFd<'_>) -> PollFd<'_> {
    PollFd::from_borrowed_fd(fd, PollFlags::IN)
}

/// A half-closed connection counts as closed.
fn closed(fd: BorrowedFd<'_>) -> PollFd<'_> {
    PollFd::from_borrowed_fd(fd, PollFlags::RDHUP)
}

fn poll_until<const COUNT: usize>(
    mut fds: [PollFd<'_>; COUNT],
    deadline: Option<Instant>,
) -> io::Result<[bool; COUNT]> {
    loop {
        let timeout =
            deadline.map(|deadline| timespec(deadline.saturating_duration_since(Instant::now())));

        match poll(&mut fds, timeout.as_ref()) {
            Ok(_) => return Ok(fds.map(|fd| !fd.revents().is_empty())),
            Err(Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

fn timespec(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: duration.subsec_nanos().into(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::Shutdown;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::net::UnixStream;
    use std::process::{Child, Command};

    use rustix::process::{Pid, PidfdFlags, pidfd_open};

    use super::*;

    struct Process {
        child: Child,
        pidfd: OwnedFd,
    }

    impl Process {
        fn sleep(seconds: &str) -> Self {
            let child = Command::new("sleep").arg(seconds).spawn().unwrap();
            let pidfd = pidfd_open(Pid::from_child(&child), PidfdFlags::empty()).unwrap();
            Self { child, pidfd }
        }

        /// The exit stays visible in the pidfd.
        fn exited() -> Self {
            let mut process = Self::sleep("0");
            process.child.wait().unwrap();
            process
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            self.child.kill().unwrap();
            self.child.wait().unwrap();
        }
    }

    fn vigil<'a>(process: &'a Process, client: &'a UnixStream, limit: Duration) -> Vigil<'a> {
        Vigil {
            process: process.pidfd.as_fd(),
            client: client.as_fd(),
            deadline: Instant::now() + limit,
        }
    }

    const SHORT: Duration = Duration::from_millis(20);
    const LONG: Duration = Duration::from_secs(10);

    #[test]
    fn a_vigil_ends_at_the_deadline() {
        let process = Process::sleep("10");
        let (client, _peer) = UnixStream::pair().unwrap();
        let (socket, _writer) = UnixStream::pair().unwrap();
        let vigil = vigil(&process, &client, SHORT);

        assert!(matches!(
            vigil.until_readable(socket.as_fd()),
            Err(Interruption::TimedOut)
        ));
        assert!(matches!(vigil.pause(LONG), Err(Interruption::TimedOut)));
    }

    #[test]
    fn a_pause_ends_before_the_deadline() {
        let process = Process::sleep("10");
        let (client, _peer) = UnixStream::pair().unwrap();

        assert!(vigil(&process, &client, LONG).pause(SHORT).is_ok());
    }

    #[test]
    fn a_vigil_ignores_input_of_the_client() {
        let process = Process::sleep("10");
        let (client, mut client_peer) = UnixStream::pair().unwrap();
        let (socket, mut writer) = UnixStream::pair().unwrap();
        client_peer.write_all(b"x").unwrap();
        writer.write_all(b"x").unwrap();
        let vigil = vigil(&process, &client, LONG);

        assert!(vigil.until_readable(socket.as_fd()).is_ok());
        assert!(vigil.pause(SHORT).is_ok());
    }

    #[test]
    fn a_vigil_reports_the_most_important_event() {
        let running = Process::sleep("10");
        let exited = Process::exited();
        let (client, client_peer) = UnixStream::pair().unwrap();
        let (socket, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(b"x").unwrap();

        assert!(
            vigil(&running, &client, LONG)
                .until_readable(socket.as_fd())
                .is_ok()
        );
        assert!(matches!(
            vigil(&exited, &client, LONG).until_readable(socket.as_fd()),
            Err(Interruption::ProcessExited)
        ));

        client_peer.shutdown(Shutdown::Write).unwrap();
        assert!(matches!(
            vigil(&exited, &client, LONG).until_readable(socket.as_fd()),
            Err(Interruption::ClientClosed)
        ));
        assert!(matches!(
            vigil(&exited, &client, LONG).pause(LONG),
            Err(Interruption::ClientClosed)
        ));
    }

    #[test]
    fn an_exit_wins_over_input() {
        let running = Process::sleep("10");
        let exited = Process::exited();
        let (client, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(b"x").unwrap();

        assert_eq!(
            input_or_exit(client.as_fd(), running.pidfd.as_fd()).unwrap(),
            IdleEvent::Input
        );
        assert_eq!(
            input_or_exit(client.as_fd(), exited.pidfd.as_fd()).unwrap(),
            IdleEvent::VmExited
        );
    }

    #[test]
    fn a_closed_client_is_an_input() {
        let running = Process::sleep("10");
        let (client, peer) = UnixStream::pair().unwrap();
        peer.shutdown(Shutdown::Write).unwrap();

        assert_eq!(
            input_or_exit(client.as_fd(), running.pidfd.as_fd()).unwrap(),
            IdleEvent::Input
        );
    }

    #[test]
    fn a_closed_client_wins_over_an_exit() {
        let exited = Process::exited();
        let (client, peer) = UnixStream::pair().unwrap();

        assert_eq!(
            exit_or_close(exited.pidfd.as_fd(), client.as_fd()).unwrap(),
            CopyEvent::Exited
        );

        peer.shutdown(Shutdown::Write).unwrap();
        assert_eq!(
            exit_or_close(exited.pidfd.as_fd(), client.as_fd()).unwrap(),
            CopyEvent::ClientClosed
        );
    }
}
