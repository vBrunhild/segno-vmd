# Makes the snapshot of the image `warm` with one jailed Firecracker.
# The paths in the jail are the same as in the service.
#
# Usage: unshare --mount make-snapshot <config.json>

config=$1
fixtures=/var/lib/fixtures
work=/var/lib/make-snapshot
root=$work/firecracker/0/root
user_id=100000

setting() {
  jq --exit-status --raw-output "$1" "$config"
}

bind() {
  touch "$2"
  mount --bind "$1" "$2"
}

mkdir -p "$root/disks" "$root/vsock" "$root/snapshot" "$fixtures"
bind "$(setting .images.boot.kernel)" "$root/kernel"
bind "$(setting .images.boot.initrd)" "$root/initrd"
bind "$(setting '.images.boot.readOnlyDisks[0].path')" "$root/disks/base"
cp "$(setting '.images.boot.writeDisks[0].path')" "$root/disks/data"
chmod 0600 "$root/disks/data"
chown "$user_id:$user_id" "$root/disks/data" "$root/vsock" "$root/snapshot"

"$(setting .jailer)" --id 0 --exec-file "$(setting .firecracker)" \
  --uid "$user_id" --gid "$user_id" --chroot-base-dir "$work" --cgroup-version 2 \
  -- --api-sock /run/firecracker.socket >"$work/console" 2>&1 &
firecracker=$!
trap 'kill "$firecracker" || true; cat "$work/console"' EXIT

api() {
  curl --silent --show-error --fail-with-body \
    --unix-socket "$root/run/firecracker.socket" \
    -X "$1" "http://localhost$2" -d "$3"
}

timeout 30 sh -c "until [ -S '$root/run/firecracker.socket' ]; do sleep 0.1; done"
api PUT /boot-source "$(jq '.images.boot | {
  kernel_image_path: "/kernel",
  initrd_path: "/initrd",
  boot_args: .kernelArgs
}' "$config")"
api PUT /drives/base '{"drive_id": "base", "path_on_host": "/disks/base",
  "is_root_device": false, "is_read_only": true}'
api PUT /drives/data '{"drive_id": "data", "path_on_host": "/disks/data",
  "is_root_device": false, "is_read_only": false}'
api PUT /machine-config "$(jq '.images.boot | {vcpu_count: .cpus, mem_size_mib: .memoryMib}' "$config")"
api PUT /vsock '{"guest_cid": 3, "uds_path": "/vsock/vsock.sock"}'
api PUT /actions '{"action_type": "InstanceStart"}'

# The file in the tmpfs of the guest shows later that a VM was restored.
guest-run "$root/vsock/vsock.sock" 'echo warm > /tmp/warm && sync'

api PATCH /vm '{"state": "Paused"}'
api PUT /snapshot/create '{"snapshot_path": "/snapshot/state", "mem_file_path": "/snapshot/memory"}'

mv "$root/snapshot/state" "$root/snapshot/memory" "$root/disks/data" "$fixtures"
chown root:root "$fixtures/state" "$fixtures/memory" "$fixtures/data"
chmod 0444 "$fixtures/state" "$fixtures/memory" "$fixtures/data"
chmod 0755 "$fixtures"
