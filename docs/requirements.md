# Requirements of segno-vmd

`segno-vmd` is a small root service for one Linux host. It starts Firecracker VMs for Segno, a workflow server that runs as a normal user. AI agents run commands inside these VMs. Everything inside a VM is untrusted.

The service exists because Firecracker's `jailer` needs root. It must be small enough for one person to audit.

## Parts

```
Segno worker (normal user) -- Unix socket, JSON lines --> segno-vmd (root) --> jailer --> firecracker (own user ID per VM)
Segno worker (normal user) -- vsock Unix socket of the VM --> program inside the VM
```

Commands, files and output of agents go directly from the worker to the VM. They never pass through `segno-vmd`.

## Requests

One JSON object per line, one response per request.

- `resolve`: an image name. It returns the ID of the image that has this name now.
- `start`: an image ID and a VM ID. It starts the VM and returns the path of its vsock socket and whether the VM was restarted.
- `stop`: stops the VM of this connection and keeps its write disks.
- `delete`: deletes the write disks of a stopped VM. Deleting a VM that does not exist succeeds, because the caller repeats it after a crash.

Rules:

- A request never contains a path, a user ID, a command or a Firecracker option.
- Unknown fields, unknown requests, invalid IDs and lines above a fixed length are refused.
- Errors are typed data. A caller can tell apart: unknown image, disks of another image, image above the limits, VM already running, VM limit reached, start failed.
- One connection owns at most one running VM. The same VM ID cannot run twice at the same time.

## Life of a VM

- The connection keeps the VM alive. If it closes for any reason, the VM stops. A killed worker therefore leaves no VM behind.
- If `segno-vmd` stops, crashes or is killed, no VM keeps running. After its restart, nothing left over from earlier VMs prevents a new start.
- The first start of a VM ID copies the write disks of the image and boots.
- Each later start boots from the existing write disks. This must also hold if the service died in the middle of the first start.
- A start of the same VM ID with another image is refused.
- A start that fails or takes too long returns an error with the end of the console output and leaves no process or mount.

## Isolation

- `jailer` starts each VM with its own unprivileged user ID and group ID. Two running VMs never share one.
- A VM process can open only its own files, the shared read-only files of its image, and the devices that Firecracker needs.
- A VM has no network interface. Its only connection is vsock.
- Memory, CPU and the number of processes of each VM are limited with cgroup v2. The number of running VMs is limited.
- Only the configured user can connect to the request socket and to the vsock sockets.
- The guest can connect out only to vsock ports for which a socket exists beside the vsock socket (`<path>_<port>`). The configured user must be able to create these, because the network proxy of the worker listens there.
- The systemd unit removes every right that the service does not need.

## Images

- Root imports images while the service runs, from any source. No change of the system configuration is necessary.
- The client can start only images that root imported. It starts an image by its ID, a hash of the complete content.
- Root gives each image a name at the import. A later import can move the name to another image. A VM keeps the image of its first start.
- A stored image never changes. An image that the disks of a VM need cannot be removed.
- An image has a kernel, an optional initrd, a kernel command line, read-only disks, write disks that are copied per VM, and a size in memory and CPUs.
- The configuration limits the memory and the CPUs of an image. The service refuses to start if the configuration is invalid.
- Disks are large (gigabytes). Shared files are not copied per VM.
- Snapshots are not part of this version. Firecracker does not defend against a crafted snapshot, so an import of a snapshot is not safe.

## Form

- Rust, edition 2024, with few dependencies. Lints in `Cargo.toml`:

  ```toml
  [lints.rust]
  unsafe_code = "forbid"

  [lints.clippy]
  enum_glob_use = "deny"
  pedantic = "deny"
  nursery = "deny"
  ```

- A Nix flake with the package, a development shell, a NixOS module and checks. `/home/brunhild/repositories/math-rocks` and `/home/brunhild/repositories/kdson` show the usual style.
- `nix flake check` runs the lints, the unit tests and a NixOS VM test with real nested Firecracker VMs. This host supports nested virtualization.
- The NixOS test covers: start, stop, restart from the disks, delete, a killed client, a killed service, another user who is refused, user IDs that differ between VMs, the refused requests, hostile image directories, and an image import while the service runs.
- Code follows `docs/coding.md`. Documentation uses short, simple sentences.
- Never run anything as root on this host, and never install the module on it. Root is used only inside the NixOS test VM.

## Known facts about Firecracker 1.18.0

- `jailer` supports only the static Firecracker binary of the same version. The one in nixpkgs is dynamic. Use the release: `https://github.com/firecracker-microvm/firecracker/releases/download/v1.18.0/firecracker-v1.18.0-x86_64.tgz`, hash `sha256-GsjuyGbdXuoU7+z2Mj4isj7qJAVFRTOKWzS8W8pmI80=`, with `release-v1.18.0-x86_64/{firecracker,jailer}-v1.18.0-x86_64`.
- Firecracker has default seccomp filters only for `musl` release builds. Other builds, such as the glibc build in nixpkgs, get an empty filter without an error (`src/firecracker/build.rs`).
- `jailer` trusts its inputs. No path that it uses may be writable by another user.
- `jailer` does not clean up. It copies the binary into the jail and creates the devices there.
- From its source, not tested: `jailer` bind mounts the jail recursively, so files that are bind mounted into it before the start should stay visible.
- With `--daemonize` or `--new-pid-ns`, killing `jailer` may not kill Firecracker.
- Do not use the balloon device or virtio-mem: GHSA-48ww-rqpp-2mgm.
- A snapshot contains the paths of its disks and of its vsock socket. They must be the same inside each jail.
- Host setup guide: `https://github.com/firecracker-microvm/firecracker/blob/v1.18.0/docs/prod-host-setup.md`.
- Working code without `jailer`, for reference: `/home/brunhild/repositories/segno/src/vm/firecracker.ts` and `/home/brunhild/repositories/segno/spikes/micro-vm`.
