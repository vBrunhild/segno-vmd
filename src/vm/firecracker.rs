//! The requests that the service sends to Firecracker.

mod http;

use std::fmt;
use std::path::Path;

use serde_json::{Value, json};

use crate::config::{CpuCount, MemoryMib};
use crate::names::DiskName;
use crate::wait::Vigil;

use self::http::HttpConnection;
use super::jail::{DISKS, INITRD, KERNEL, SNAPSHOT_MEMORY, SNAPSHOT_STATE, VSOCK_SOCKET};

pub use self::http::ApiError;

pub enum ApiRequest<'a> {
    SetBootSource {
        kernel_args: &'a str,
    },
    AddDrive {
        name: &'a DiskName,
        access: DriveAccess,
    },
    SetMachine {
        cpus: CpuCount,
        memory: MemoryMib,
    },
    AddVsock,
    /// The guest stays paused.
    LoadSnapshot,
    StartInstance,
    ResumeVm,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DriveAccess {
    ReadOnly,
    ReadWrite,
}

impl ApiRequest<'_> {
    fn endpoint(&self) -> Endpoint {
        let (method, path) = match self {
            Self::SetBootSource { .. } => ("PUT", "/boot-source".to_owned()),
            Self::AddDrive { name, .. } => ("PUT", format!("/drives/{name}")),
            Self::SetMachine { .. } => ("PUT", "/machine-config".to_owned()),
            Self::AddVsock => ("PUT", "/vsock".to_owned()),
            Self::LoadSnapshot => ("PUT", "/snapshot/load".to_owned()),
            Self::StartInstance => ("PUT", "/actions".to_owned()),
            Self::ResumeVm => ("PATCH", "/vm".to_owned()),
        };

        Endpoint { method, path }
    }

    fn body(&self) -> Value {
        match self {
            Self::SetBootSource { kernel_args } => json!({
                "kernel_image_path": KERNEL,
                "initrd_path": INITRD,
                "boot_args": kernel_args,
            }),
            Self::AddDrive { name, access } => json!({
                "drive_id": name.to_string(),
                "path_on_host": format!("{DISKS}/{name}"),
                "is_root_device": false,
                "is_read_only": *access == DriveAccess::ReadOnly,
            }),
            Self::SetMachine { cpus, memory } => json!({
                "vcpu_count": cpus,
                "mem_size_mib": memory,
            }),
            Self::AddVsock => json!({
                "guest_cid": 3,
                "uds_path": VSOCK_SOCKET,
            }),
            Self::LoadSnapshot => json!({
                "snapshot_path": SNAPSHOT_STATE,
                "mem_backend": {"backend_type": "File", "backend_path": SNAPSHOT_MEMORY},
                "resume_vm": false,
            }),
            Self::StartInstance => json!({"action_type": "InstanceStart"}),
            Self::ResumeVm => json!({"state": "Resumed"}),
        }
    }
}

#[derive(Debug)]
struct Endpoint {
    method: &'static str,
    path: String,
}

impl fmt::Display for Endpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.method, self.path)
    }
}

pub struct FirecrackerApi {
    connection: HttpConnection,
}

impl FirecrackerApi {
    pub fn connect(socket: &Path, vigil: &Vigil<'_>) -> Result<Self, ApiError> {
        Ok(Self {
            connection: HttpConnection::open(socket, vigil)?,
        })
    }

    pub fn send(
        &mut self,
        vigil: &Vigil<'_>,
        request: &ApiRequest<'_>,
    ) -> Result<(), FailedRequest> {
        let endpoint = request.endpoint();

        self.connection
            .request(vigil, &endpoint.to_string(), &request.body())
            .map_err(|error| FailedRequest { endpoint, error })
    }
}

#[derive(Debug)]
pub struct FailedRequest {
    endpoint: Endpoint,
    error: ApiError,
}

impl fmt::Display for FailedRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.endpoint, self.error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::examples::{cpus, memory};
    use crate::names::examples::disk_name;

    fn assert_request(request: &ApiRequest<'_>, endpoint: &str, body: &Value) {
        assert_eq!(request.endpoint().to_string(), endpoint);
        assert_eq!(&request.body(), body);
    }

    #[test]
    fn the_requests_of_a_boot() {
        assert_request(
            &ApiRequest::SetBootSource {
                kernel_args: "console=ttyS0",
            },
            "PUT /boot-source",
            &json!({
                "kernel_image_path": "/kernel",
                "initrd_path": "/initrd",
                "boot_args": "console=ttyS0",
            }),
        );
        for (access, is_read_only) in [
            (DriveAccess::ReadOnly, true),
            (DriveAccess::ReadWrite, false),
        ] {
            assert_request(
                &ApiRequest::AddDrive {
                    name: &disk_name("data"),
                    access,
                },
                "PUT /drives/data",
                &json!({
                    "drive_id": "data",
                    "path_on_host": "/disks/data",
                    "is_root_device": false,
                    "is_read_only": is_read_only,
                }),
            );
        }
        assert_request(
            &ApiRequest::SetMachine {
                cpus: cpus(2),
                memory: memory(256),
            },
            "PUT /machine-config",
            &json!({"vcpu_count": 2, "mem_size_mib": 256}),
        );
        assert_request(
            &ApiRequest::AddVsock,
            "PUT /vsock",
            &json!({"guest_cid": 3, "uds_path": "/vsock/vsock.sock"}),
        );
        assert_request(
            &ApiRequest::StartInstance,
            "PUT /actions",
            &json!({"action_type": "InstanceStart"}),
        );
    }

    #[test]
    fn the_requests_of_a_restore() {
        assert_request(
            &ApiRequest::LoadSnapshot,
            "PUT /snapshot/load",
            &json!({
                "snapshot_path": "/snapshot/state",
                "mem_backend": {"backend_type": "File", "backend_path": "/snapshot/memory"},
                "resume_vm": false,
            }),
        );
        assert_request(
            &ApiRequest::ResumeVm,
            "PATCH /vm",
            &json!({"state": "Resumed"}),
        );
    }
}
