//! One connection of the request socket. It keeps its VM alive.

use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use crate::log::Event;
use crate::names::{ImageName, VmId};
use crate::protocol::lines::{Line, LineReader};
use crate::protocol::{InvalidRequest, Request, RequestError, Response, parse_request};
use crate::registry::{Registry, ReserveError, VmInUse};
use crate::vm::disks::{self, StartKind};
use crate::vm::{self, RunningVm, VmHost};
use crate::wait::{IdleEvent, input_or_exit};

pub struct Environment {
    pub host: VmHost,
    pub registry: Arc<Registry>,
}

/// Returns when the connection ends. The VM of the connection stops then.
pub fn serve(environment: &Environment, stream: &UnixStream) {
    let mut connection = Connection {
        environment,
        stream,
        lines: LineReader::new(stream),
        running: None,
    };

    if let Err(error) = connection.answer_requests() {
        Event::ConnectionFailed {
            reason: error.to_string(),
        }
        .write();
    }
}

struct Connection<'a> {
    environment: &'a Environment,
    stream: &'a UnixStream,
    lines: LineReader<&'a UnixStream>,
    running: Option<RunningVm>,
}

impl Connection<'_> {
    fn answer_requests(&mut self) -> io::Result<()> {
        loop {
            match self.next_line()? {
                Line::Complete(line) => {
                    let response = self.answer(&line).unwrap_or_else(Response::Error);
                    self.send(&response)?;
                }
                // The rest of the line is still in the socket, so no request can follow.
                Line::TooLong => {
                    return self.send(&Response::Error(InvalidRequest::LineTooLong.into()));
                }
                Line::End => return Ok(()),
            }
        }
    }

    fn next_line(&mut self) -> io::Result<Line> {
        loop {
            if let Some(line) = self.lines.buffered_line() {
                return Ok(line);
            }

            self.stop_vm_if_it_exits_before_input()?;
            self.lines.fill()?;
        }
    }

    /// A client that sends nothing must not delay the teardown of a VM that exited.
    fn stop_vm_if_it_exits_before_input(&mut self) -> io::Result<()> {
        let Some(vm) = &self.running else {
            return Ok(());
        };

        match input_or_exit(self.stream.as_fd(), vm.process())? {
            IdleEvent::VmExited => self.running = None,
            IdleEvent::Input => {}
        }

        Ok(())
    }

    fn send(&self, response: &Response) -> io::Result<()> {
        let mut stream = self.stream;

        stream.write_all(response.to_line().as_bytes())
    }

    fn answer(&mut self, line: &[u8]) -> Result<Response, RequestError> {
        match parse_request(line)? {
            Request::Start { image, vm } => self.start(&image, &vm),
            Request::Stop {} => {
                self.running = None;
                Ok(Response::Done)
            }
            Request::Delete { vm } => self.delete(&vm),
        }
    }

    fn start(&mut self, image: &ImageName, vm: &VmId) -> Result<Response, RequestError> {
        if self.running.is_some() {
            return Err(InvalidRequest::VmAlreadyOnConnection.into());
        }

        let host = &self.environment.host;
        let image = host
            .config
            .images
            .get(image)
            .ok_or(RequestError::UnknownImage)?;
        let reservation = self.environment.registry.reserve(vm)?;

        let running = vm::start(host, reservation, image, self.stream).map_err(|failure| {
            let reason = failure.error.to_string();
            Event::StartFailed {
                vm,
                reason: reason.clone(),
            }
            .write();

            RequestError::StartFailed {
                reason,
                console: failure.console,
            }
        })?;

        let response = Response::Started {
            vsock: running.vsock_socket(),
            restarted: running.start_kind() == StartKind::Restart,
        };
        self.running = Some(running);

        Ok(response)
    }

    fn delete(&self, vm: &VmId) -> Result<Response, RequestError> {
        let claim = self.environment.registry.claim_deletion(vm)?;

        disks::delete(&self.environment.host.disks, &claim).map_err(|error| {
            RequestError::Internal {
                reason: format!("delete of {vm}: {error}"),
            }
        })?;

        Ok(Response::Done)
    }
}

impl From<ReserveError> for RequestError {
    fn from(error: ReserveError) -> Self {
        match error {
            ReserveError::InUse => Self::VmAlreadyRunning,
            ReserveError::LimitReached => Self::VmLimitReached,
        }
    }
}

impl From<VmInUse> for RequestError {
    fn from(VmInUse: VmInUse) -> Self {
        Self::VmAlreadyRunning
    }
}
