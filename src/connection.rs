use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use crate::images::{ImageId, ImageStore, OpenImageError, ResolveError};
use crate::log::Event;
use crate::names::VmId;
use crate::protocol::lines::{Line, LineReader};
use crate::protocol::{InvalidRequest, Request, RequestError, Response, parse_request};
use crate::registry::{Registry, ReserveError, VmInUse};
use crate::vm::disks::{self, PrepareError, StartKind};
use crate::vm::{self, RunningVm, StartError, StartFailure, VmHost};
use crate::wait::{IdleEvent, input_or_exit};

pub struct Environment {
    pub host: VmHost,
    pub images: ImageStore,
    pub registry: Arc<Registry>,
}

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
    /// Ends with the connection, so a dead worker leaves no VM behind.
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
                // The service does not search for the start of the next line, so the connection ends.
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
            Request::Resolve { name } => {
                let image = self.environment.images.resolve(&name)?;
                Ok(Response::Resolved { image })
            }
            Request::Start { image, vm } => self.start(&image, &vm),
            Request::Stop {} => {
                self.running = None;
                Ok(Response::Done)
            }
            Request::Delete { vm } => self.delete(&vm),
        }
    }

    fn start(&mut self, image: &ImageId, vm: &VmId) -> Result<Response, RequestError> {
        if self.running.is_some() {
            return Err(InvalidRequest::VmAlreadyOnConnection.into());
        }

        let host = &self.environment.host;
        let leased = self
            .environment
            .images
            .open(image, &host.config.image_limits)
            .inspect_err(|error| {
                if let OpenImageError::Damaged(damage) = error {
                    Event::ImageDamaged {
                        image,
                        reason: damage.to_string(),
                    }
                    .write();
                }
            })?;
        let reservation = self.environment.registry.reserve(vm)?;

        let running = vm::start(host, reservation, leased, self.stream).inspect_err(|failure| {
            Event::StartFailed {
                vm,
                reason: failure.error.to_string(),
            }
            .write();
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
                reason: format!("delete of {vm}: {}", error.io_error()),
            }
        })?;

        Ok(Response::Done)
    }
}

impl From<ResolveError> for RequestError {
    fn from(error: ResolveError) -> Self {
        match error {
            ResolveError::Unknown => Self::UnknownImage,
            ResolveError::Damaged(error) => Self::Internal {
                reason: format!("damaged image name: {error}"),
            },
            ResolveError::Read(error) => Self::Internal {
                reason: format!("image name: {}", error.io_error()),
            },
        }
    }
}

impl From<OpenImageError> for RequestError {
    fn from(error: OpenImageError) -> Self {
        match error {
            OpenImageError::Unknown => Self::UnknownImage,
            OpenImageError::TooLarge => Self::ImageTooLarge,
            OpenImageError::Damaged(damage) => Self::Internal {
                reason: format!("damaged image: {}", damage.cause()),
            },
            OpenImageError::Store(error) => Self::Internal {
                reason: format!("image store: {}", error.io_error()),
            },
        }
    }
}

impl From<StartFailure> for RequestError {
    fn from(failure: StartFailure) -> Self {
        match failure.error {
            StartError::Disks(PrepareError::OtherImage(image)) => Self::ImageMismatch { image },
            StartError::Disks(PrepareError::ImageRecord(error)) => Self::Internal {
                reason: format!("image record of the VM: {}", error.cause()),
            },
            error @ (StartError::Disks(
                PrepareError::MissingDisk(_)
                | PrepareError::ClientClosed
                | PrepareError::Copy { .. }
                | PrepareError::Path(_),
            )
            | StartError::Path(_)
            | StartError::Connect(_)
            | StartError::Request(_)) => Self::StartFailed {
                reason: error.to_string(),
                console: failure.console,
            },
        }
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
