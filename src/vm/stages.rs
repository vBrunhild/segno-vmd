//! Each step consumes the stage before it, so no step can be left out.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Instant;

use crate::images::spec::Image;
use crate::users::ClientUserId;
use crate::wait::Vigil;

use super::disks::StartKind;
use super::firecracker::{ApiRequest, DriveAccess, FailedRequest, FirecrackerApi};
use super::jail::INITRD;
use super::{StartError, VmGuard, VmHost};

pub struct StartPlan<'a> {
    pub host: &'a VmHost,
    pub image: &'a Image,
    pub client: &'a UnixStream,
    pub deadline: Instant,
}

impl StartPlan<'_> {
    fn vigil<'a>(&'a self, process: &'a OwnedFd) -> Vigil<'a> {
        Vigil {
            process: process.as_fd(),
            client: self.client.as_fd(),
            deadline: self.deadline,
        }
    }
}

pub struct MountedJail<'a> {
    vm: VmGuard,
    plan: StartPlan<'a>,
}

impl<'a> MountedJail<'a> {
    pub fn mount(vm: VmGuard, plan: StartPlan<'a>) -> Result<Self, StartError> {
        vm.jail.mount(plan.image, &vm.disks)?;

        Ok(Self { vm, plan })
    }

    pub fn launch(mut self) -> Result<LaunchedVm<'a>, StartError> {
        let process = self.vm.launch(self.plan.host, self.plan.image)?;

        Ok(LaunchedVm {
            vm: self.vm,
            plan: self.plan,
            process,
        })
    }
}

pub struct LaunchedVm<'a> {
    vm: VmGuard,
    plan: StartPlan<'a>,
    process: OwnedFd,
}

impl<'a> LaunchedVm<'a> {
    pub fn configure(self) -> Result<ConfiguredVm<'a>, StartError> {
        let vigil = self.plan.vigil(&self.process);
        let mut api = FirecrackerApi::connect(&self.vm.jail.api_socket(), &vigil)
            .map_err(StartError::Connect)?;

        send_configuration(&mut api, &vigil, self.plan.image)?;

        Ok(ConfiguredVm {
            vm: self.vm,
            plan: self.plan,
            process: self.process,
            api,
        })
    }
}

fn send_configuration(
    api: &mut FirecrackerApi,
    vigil: &Vigil<'_>,
    image: &Image,
) -> Result<(), FailedRequest> {
    let boot_source = ApiRequest::SetBootSource {
        initrd: image.initrd.as_ref().map(|_| INITRD),
        kernel_args: &image.kernel_args,
    };
    api.send(vigil, &boot_source)?;

    // The guest names the disks in this order: vda, vdb, …
    let read_only = image.disks.read_only().iter().map(|disk| &disk.name);
    let writable = image.disks.writable().iter().map(|disk| &disk.name);
    let drives = read_only
        .map(|name| (name, DriveAccess::ReadOnly))
        .chain(writable.map(|name| (name, DriveAccess::ReadWrite)));
    for (name, access) in drives {
        api.send(vigil, &ApiRequest::AddDrive { name, access })?;
    }

    let machine = ApiRequest::SetMachine {
        cpus: image.cpus,
        memory: image.memory,
    };
    api.send(vigil, &machine)?;
    api.send(vigil, &ApiRequest::AddVsock)
}

pub struct ConfiguredVm<'a> {
    vm: VmGuard,
    plan: StartPlan<'a>,
    process: OwnedFd,
    api: FirecrackerApi,
}

impl<'a> ConfiguredVm<'a> {
    pub fn hand_vsock_to(self, client: ClientUserId) -> Result<ReachableVm<'a>, StartError> {
        self.vm.jail.hand_vsock_to(client)?;

        Ok(ReachableVm {
            vm: self.vm,
            plan: self.plan,
            process: self.process,
            api: self.api,
        })
    }
}

pub struct ReachableVm<'a> {
    vm: VmGuard,
    plan: StartPlan<'a>,
    process: OwnedFd,
    api: FirecrackerApi,
}

impl ReachableVm<'_> {
    pub fn run(mut self) -> Result<RunningVm, StartError> {
        let vigil = self.plan.vigil(&self.process);
        self.api.send(&vigil, &ApiRequest::StartInstance)?;

        self.vm.keep_disks();

        Ok(RunningVm {
            vm: self.vm,
            process: self.process,
        })
    }
}

pub struct RunningVm {
    vm: VmGuard,
    process: OwnedFd,
}

impl RunningVm {
    pub fn process(&self) -> BorrowedFd<'_> {
        self.process.as_fd()
    }

    pub fn vsock_socket(&self) -> PathBuf {
        self.vm.jail.vsock_socket()
    }

    pub const fn start_kind(&self) -> StartKind {
        self.vm.disks.kind()
    }
}
