# segno-vmd

`segno-vmd` is a small root service for one Linux host.
It starts Firecracker VMs for the Segno worker.
The worker runs as a normal user.
Each VM runs under `jailer` with its own user ID.

Commands, files and output go directly from the worker to the VM through vsock.
They never pass through `segno-vmd`.

It runs on `x86_64-linux` with KVM and cgroup v2.

## Module

Import `nixosModules.default` from the flake.

```nix
services.segno-vmd = {
  enable = true;
  user = "segno";
  maxVms = 4;
  images.agent = {
    kernel = "${guest}/vmlinux";
    initrd = "${guest}/initrd";
    kernelArgs = "console=ttyS0 reboot=k panic=1";
    readOnlyDisks = [{name = "system"; path = "${guest}/system.ext4";}];
    writeDisks = [{name = "data"; path = "${guest}/data.ext4";}];
    memoryMib = 2048;
    cpus = 2;
    snapshot = null;
  };
};
```

Options under `services.segno-vmd`:

| Option | Meaning |
|---|---|
| `enable` | Turns the service on. |
| `package` | The `segno-vmd` package. |
| `user` | The only user who may connect. It must exist in `/etc/passwd`. It cannot be root or a user of the VMs. The module does not create it. |
| `maxVms` | How many VMs may run at the same time. |
| `images.<name>.kernel` | An uncompressed kernel (`vmlinux`). |
| `images.<name>.initrd` | The initrd. |
| `images.<name>.kernelArgs` | The kernel command line. |
| `images.<name>.readOnlyDisks` | A list of `{ name, path }`. All VMs share these files. |
| `images.<name>.writeDisks` | A list of `{ name, path }`. Each VM gets its own copy. |
| `images.<name>.memoryMib` | The memory of the guest. |
| `images.<name>.cpus` | 1 to 32. |
| `images.<name>.snapshot` | `null` or `{ state, memory }`. |

A disk name has only letters, digits and `_`.
The guest sees the read-only disks first, then the write disks, each in the listed order.
So they are `vda`, `vdb` and so on.

The service refuses to start if a configured file does not meet these rules:

- It is a regular file, owned by root, not writable by group or others.
- Each parent directory is owned by root and not writable by group or others.
  A sticky directory, such as `/nix/store`, is allowed.
- Kernel, initrd, read-only disks and snapshot files are readable by all users.

Image files cannot be under `/home`, `/root`, `/tmp` or `/var/tmp`.
The service cannot see these directories.

A change of the configuration restarts the service. This stops all VMs.

Each VM may use its guest memory plus 128 MiB, no swap, `cpus` CPUs and `cpus + 8` processes.
The VMs use the user IDs and group IDs from `0x70000000` on. Do not use them for other things.

## Protocol

The socket is `/run/segno-vmd/vmd.sock`.
Send one JSON object per line. Each request gets one line as the answer.

```
{"request":"start","image":"agent","vm":"run-7"}
{"request":"stop"}
{"request":"delete","vm":"run-7"}
```

```
{"ok":true,"vsock":"/run/segno-vmd/vsock/run-7/vsock.sock","restarted":false}
{"ok":true}
{"ok":false,"error":{"type":"vm_limit_reached"}}
```

A VM ID and an image name start with a letter or a digit.
They have only letters, digits and `-`, and at most 64 characters.
A line has at most 4096 bytes. After a longer line, the service closes the connection.

- `start` starts the VM. It answers when the VM runs.
  It does not wait for a program in the guest.
- `stop` kills the VM of this connection, like power off. It keeps the write disks.
  Without a VM it also answers `ok`.
- `delete` deletes the write disks of a stopped VM.
  It also answers `ok` if there is no such VM.

One connection owns at most one running VM.
The VM stops when the connection closes. A half-closed connection counts as closed.

| Error type | Fields | Meaning |
|---|---|---|
| `unknown_image` | | No image has this name. |
| `vm_already_running` | | A VM with this ID runs, starts, stops or is being deleted. |
| `vm_limit_reached` | | `maxVms` VMs run. |
| `start_failed` | `reason`, `console` | The VM did not start. `console` is the end of its console output. |
| `invalid_request` | `reason` | The request is wrong. |
| `internal` | `reason` | The service failed. |

After an error the connection stays open. The only exception is a too long line.

## Disks and starts

The first start of a VM ID copies the write disks to `/var/lib/segno-vmd/vms/<vm>/`.
It restores the snapshot of the image. Without a snapshot it boots.

Each later start boots from these disks. It never restores the snapshot.
The answer has `"restarted":true`.

If a first start fails for any reason, the copies are removed.
The next start is a first start again.
If the service dies during a first start, the copies stay. The next start boots from them.

A start fails after 60 seconds. The disk copy does not count.

Data that the guest flushed can be lost if the host loses power.

**Warning:** The service does not record the image of a VM ID.
A later start with another image that has the same write disk names works.
It boots the old disks with the new kernel and the new read-only disks.
Use `delete` first if this is not wanted.

## Logs

The service writes one JSON object per line to stderr. The journal of the unit holds them.
The field `event` names the event, for example `start_failed`.
A log line never holds output of a guest.

## Duties of the worker

- Keep the connection open as long as the VM shall run.
- After `start`, retry `CONNECT` until the guest listens.
  To connect, open the `vsock` path, send `CONNECT <port>` and read the `OK` line.
- To let the guest connect to port `<port>`, listen on `<vsock path>_<port>`.
  Then run `chmod 0666` on this socket. Without it the VM cannot connect.
- Run `sync` in the guest before `stop` if the data is needed.
- After a restart of the worker, retry a start that answers `vm_already_running`.
  The old VM may need a moment to stop.
- Retry a `start` or a `delete` that answers `vm_already_running` while a `delete` of the same VM runs.

## Duties of the guest

Retry outgoing vsock connections.
The worker can create its sockets only after the answer to `start`. The guest already runs then.

## Snapshots

This version does not make snapshots. A snapshot must be made like this:

- Use the paths inside the jail: `/kernel`, `/initrd`, `/disks/<name>` and `/vsock/vsock.sock`.
- Use the same disk names, disk order and read-only flags as the image.
- Use the drive ID that is equal to the disk name.
- Use the same `cpus` and `memoryMib`.
- Use vsock with `guest_cid` 3.
- Use no network device, no balloon, no virtio-mem and no `--enable-pci`.
- The write disk files of the image must be the disks from the moment of the snapshot.

The service loads the files as `/snapshot/state` and `/snapshot/memory`.
After a restore, open vsock connections are reset. Listeners in the guest stay.

## Development

```
nix develop
cargo test
cargo kani
nix flake check
```

`nix flake check` runs the lints, the unit tests, the Kani proofs and a NixOS test with real nested VMs.
Nix sees only files that Git tracks.
