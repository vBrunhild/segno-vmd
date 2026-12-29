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
  maxMemoryMib = 4096;
  maxCpus = 4;
};
```

Options under `services.segno-vmd`:

| Option | Meaning |
|---|---|
| `enable` | Turns the service on. |
| `package` | The `segno-vmd` package. |
| `user` | The only user who may connect. It must exist in `/etc/passwd`. It cannot be root or a user of the VMs. The module does not create it. |
| `maxVms` | How many VMs may run at the same time. |
| `maxMemoryMib` | The largest guest memory that an image may ask for. |
| `maxCpus` | The largest number of CPUs that an image may ask for, 1 to 32. |

The module also installs the `segno-vmd` command.

A change of the configuration restarts the service. This stops all VMs.

Each VM may use its guest memory plus 128 MiB, no swap, `cpus` CPUs and `cpus + 8` processes.
The VMs use the user IDs and group IDs from `0x70000000` on. Do not use them for other things.

## Images

An image is a directory with `image.json` and the files that it names.
Any tool can make it. Root imports it while the service runs:

```
$ sudo segno-vmd import my-image ./my-image
sha256:9f2c…
```

The command copies the image into a store that only root can reach, and prints the image ID.
A large image can take several minutes. In a terminal, the command shows its progress.
The import is the approval: the client can start each image in the store, and no other image.

The first argument is the name of the image. The client uses it to find the image ID.
A name starts with a letter or a digit. It has only letters, digits and `-`, and at most 64 characters.
An import with a used name moves the name to the new image. The old image stays in the store,
and the VMs that have disks of it keep it. Note the ID of the old image, because you need it to remove the image.

**Import only if the client cannot change the files, the directory or any parent directory.**
Otherwise the client can replace the content after you looked at it.

### Format

```json
{
  "version": 1,
  "kernel": "vmlinux",
  "initrd": "initrd",
  "kernelArgs": "console=ttyS0 reboot=k panic=1",
  "memoryMib": 2048,
  "cpus": 2,
  "readOnlyDisks": [{ "name": "system", "file": "system.ext4" }],
  "writeDisks": [{ "name": "data", "file": "data.ext4" }]
}
```

| Field | Meaning |
|---|---|
| `version` | Always 1. |
| `kernel` | An uncompressed kernel (`vmlinux`). |
| `initrd` | Optional. Without it, the kernel needs built-in drivers for virtio-mmio, virtio block devices and the file system of its root disk. |
| `kernelArgs` | The kernel command line. |
| `memoryMib` | The memory of the guest. |
| `cpus` | 1 to 32. |
| `readOnlyDisks` | All VMs of the image share these files. |
| `writeDisks` | Each VM gets its own copy. |

- All fields except `initrd` are required. An unknown field is an error.
- `image.json` has at most 64 KiB.
- Each file is a regular file directly in the directory. A symbolic link is refused.
  The directory itself can be a symbolic link, such as `./result`.
- A disk name has only letters, digits and `_`. No two disks have the same name.
- The guest sees the read-only disks first, then the write disks, each in the listed order.
  So they are `vda`, `vdb` and so on.
- The import does not limit the size of an image. If the disk is full, the import fails and removes its copy.

### Image ID

The ID is the SHA-256 of a manifest: `image.json` with the digest of each file in place of its name.
The same content gives the same ID on each host.
The names of the source files do not change the ID. Each other change gives a new ID.

### Example with Nix

Copy the files with `cp`. `linkFarm` makes symbolic links, which the import refuses.

```nix
pkgs.runCommand "my-image" {} ''
  mkdir $out
  cp ${spec} $out/image.json
  cp ${kernel.dev}/vmlinux $out/vmlinux
  cp ${rootDisk} $out/root.ext4
''
```

`nix/test/guest.nix` is a complete image with an initrd.
`nix/test/guest-without-initrd.nix` is a complete image that boots from its read-only disk.

### Example without Nix

The kernel needs built-in drivers for virtio-mmio, virtio block devices and ext4.
`rootfs` is a directory with the files of the guest, for example from `docker export`.
It needs an init program at `/sbin/init`, and a program that listens on vsock for the client.
Container images often have neither. Add them before you make the disk.

```
mkdir my-image
cp linux/vmlinux my-image/vmlinux
truncate -s 2G my-image/root.ext4
mkfs.ext4 -d rootfs my-image/root.ext4
cat > my-image/image.json <<'EOF'
{
  "version": 1,
  "kernel": "vmlinux",
  "kernelArgs": "console=ttyS0 reboot=k panic=1 root=/dev/vda ro init=/sbin/init",
  "memoryMib": 1024,
  "cpus": 1,
  "readOnlyDisks": [{ "name": "root", "file": "root.ext4" }],
  "writeDisks": []
}
EOF
sudo segno-vmd import my-image ./my-image
```

### Remove an image

```
sudo segno-vmd remove sha256:9f2c…
```

The command also removes the names of the image.

The command refuses if the disks of a VM need the image, and names these VMs. Delete them first.
It also refuses while a VM starts. Try again then.
It also refuses if the image record of any VM is missing or damaged, because that VM can need the image.
The message names the record. Delete that VM first.

The client can block a removal, because it can start VMs and keep their disks.
To remove an image in any case:

1. Stop the service.
2. Delete the directories of the named VMs in `/var/lib/segno-vmd/vms`.
3. Remove the image.
4. Start the service.

### Repair an image

If a stored image is damaged, a start answers `internal`. The event `image_damaged` in the log has the path.

1. Stop the service.
2. Delete the directory of the image in `/var/lib/segno-vmd/images`. Its name is the ID without `sha256:`.
3. Import the image again with the same name.
4. Start the service.

## Protocol

The socket is `/run/segno-vmd/vmd.sock`.
Send one JSON object per line. Each request gets one line as the answer.

```
{"request":"resolve","name":"my-image"}
{"request":"start","image":"sha256:9f2c…","vm":"run-7"}
{"request":"stop"}
{"request":"delete","vm":"run-7"}
```

```
{"ok":true,"image":"sha256:9f2c…"}
{"ok":true,"vsock":"/run/segno-vmd/vsock/run-7/vsock.sock","restarted":false}
{"ok":true}
{"ok":false,"error":{"type":"vm_limit_reached"}}
```

A VM ID starts with a letter or a digit.
It has only letters, digits and `-`, and at most 64 characters.
An image ID is `sha256:` and 64 lowercase hex digits.
A line has at most 4096 bytes. After a longer line, the service closes the connection.

- `resolve` answers with the ID of the image that has this name now.
  Store the ID for the later starts of a VM, because its disks fit only that image.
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
| `unknown_image` | | The store has no image with this ID or name. |
| `image_mismatch` | `image` | The disks of this VM belong to the image in `image`. |
| `image_too_large` | | The image needs more memory or CPUs than the configuration allows. |
| `vm_already_running` | | A VM with this ID runs, starts, stops or is being deleted. |
| `vm_limit_reached` | | `maxVms` VMs run. |
| `start_failed` | `reason`, `console` | The VM did not start. `console` is the end of its console output. |
| `invalid_request` | `reason` | The request is wrong. |
| `internal` | `reason` | The service failed. |

After an error the connection stays open. The only exception is a too long line.

## Disks and starts

The first start of a VM ID copies the write disks to `/var/lib/segno-vmd/vms/<vm>/`.

Each later start boots from these disks.
The answer has `"restarted":true`.

If a first start fails for any reason, the copies are removed.
The next start is a first start again.
If the service dies during a first start, the copies stay. The next start boots from them.

A start fails after 60 seconds. The disk copy does not count.

Data that the guest flushed can be lost if the host loses power.

The disks of a VM belong to the image of its first start.
A start with another image answers `image_mismatch` and does not change the disks.
To change the image, use `delete` first. This deletes the data of the VM.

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

## Development

```
nix develop
cargo test
cargo kani
nix flake check
```

`nix flake check` runs the lints, the unit tests, the Kani proofs and a NixOS test with real nested VMs.
Nix sees only files that Git tracks.

## License

[MIT](LICENSE)
