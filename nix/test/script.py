import json
import re
import shlex
import time

SOCKET = "/run/segno-vmd/vmd.sock"
VSOCK = "/run/segno-vmd/vsock"
STATE = "/var/lib/segno-vmd/vms"
CGROUP = "/sys/fs/cgroup/system.slice/segno-vmd.service"
IMAGES = "/var/lib/segno-vmd/images"
BOOT_SOURCE = "/etc/boot-image"
BAD = "/var/lib/bad-config"

# The mounts are only visible to the service.
CLEAN = (
    "! pgrep -x 'firecracker|jailer'"
    " && ! grep /run/segno-vmd/jails"
    " /proc/$(systemctl show -p MainPID --value segno-vmd)/mountinfo"
    ' && test -z "$(find /run/segno-vmd/jails/firecracker /run/segno-vmd/vsock'
    ' -mindepth 1 2>/dev/null)"'
    f' && test -z "$(find {CGROUP}/vms -mindepth 1 -type d 2>/dev/null)"'
)


def assert_clean() -> None:
    machine.succeed(CLEAN)


def wait_until_clean(timeout: int = 30) -> None:
    machine.wait_until_succeeds(CLEAN, timeout=timeout)


def main_pid() -> str:
    return machine.succeed("systemctl show -p MainPID --value segno-vmd").strip()


def wait_for_service() -> None:
    # The service is `Type=simple`, so its start returns before the socket is ready.
    machine.wait_until_succeeds(
        f"runuser -u segno -- socat -u /dev/null UNIX-CONNECT:{SOCKET}", timeout=60
    )


def kill_service() -> None:
    old = main_pid()
    machine.succeed("systemctl kill -s KILL --kill-whom=main segno-vmd")
    machine.wait_until_succeeds(
        "pid=$(systemctl show -p MainPID --value segno-vmd)"
        f" && test $pid != 0 && test $pid != {old}",
        timeout=60,
    )
    machine.wait_until_fails("pgrep -x 'firecracker|jailer'", timeout=30)
    wait_for_service()


class Client:
    count = 0

    def __init__(self) -> None:
        Client.count += 1
        self.unit = f"client-{Client.count}"
        self.directory = f"/tmp/clients/{self.unit}"
        self.posted = 0
        machine.succeed(
            f"mkdir -p {self.directory}",
            f"touch {self.directory}/in",
            f"chown -R segno {self.directory}",
        )
        command = f"tail -n +1 -f in | socat - UNIX-CONNECT:{SOCKET} > out"
        machine.succeed(
            f"systemd-run --uid=segno --unit={self.unit}"
            f" --working-directory={self.directory}"
            " --setenv=PATH=/run/current-system/sw/bin"
            f" /run/current-system/sw/bin/sh -c {shlex.quote(command)}"
        )

    def post(self, request: object) -> None:
        line = request if isinstance(request, str) else json.dumps(request)
        machine.succeed(f"echo {shlex.quote(line)} >> {self.directory}/in")
        self.posted += 1

    def send(self, request: object) -> dict:
        self.post(request)
        out = f"{self.directory}/out"
        machine.wait_until_succeeds(
            f"test $(wc -l < {out}) -ge {self.posted}", timeout=120
        )
        return json.loads(machine.succeed(f"sed -n {self.posted}p {out}"))

    def assert_unanswered(self) -> None:
        machine.succeed(
            f"test $(wc -l < {self.directory}/out) -eq {self.posted - 1}"
        )

    def resolves(self, name: str, image: str) -> None:
        answer = self.send({"request": "resolve", "name": name})
        assert answer == {"ok": True, "image": image}, answer

    def start(self, image: str, vm: str, restarted: bool) -> None:
        answer = self.send({"request": "start", "image": image, "vm": vm})
        expected = {
            "ok": True,
            "vsock": f"{VSOCK}/{vm}/vsock.sock",
            "restarted": restarted,
        }
        assert answer == expected, answer

    def start_after_kill(self, image: str, vm: str) -> dict:
        # The ID is free only after the removal of the disks, which no other check sees.
        for _ in range(100):
            answer = self.send({"request": "start", "image": image, "vm": vm})
            if answer.get("error") != {"type": "vm_already_running"}:
                break
            time.sleep(0.1)
        assert answer["ok"] is True, answer
        return answer

    def stop(self) -> None:
        answer = self.send({"request": "stop"})
        assert answer == {"ok": True}, answer

    def delete(self, vm: str) -> None:
        answer = self.send({"request": "delete", "vm": vm})
        assert answer == {"ok": True}, answer

    def refused(self, request: object, error: str) -> dict:
        answer = self.send(request)
        assert answer["ok"] is False, answer
        assert answer["error"]["type"] == error, answer
        return answer["error"]

    def kill(self) -> None:
        machine.succeed(f"systemctl kill -s KILL {self.unit}")


def guest(vm: str, command: str) -> str:
    return machine.succeed(
        f"runuser -u segno -- guest-run {VSOCK}/{vm}/vsock.sock {shlex.quote(command)}"
    ).strip()


def vm_pid(vm: str) -> str:
    wanted = machine.succeed(f"stat -c %d:%i {VSOCK}/{vm}")
    for pid in machine.succeed("pgrep -x firecracker").split():
        if machine.succeed(f"stat -L -c %d:%i /proc/{pid}/root/vsock") == wanted:
            return pid
    raise AssertionError(f"no process of {vm}")


def process_status(pid: str) -> dict:
    lines = machine.succeed(f"cat /proc/{pid}/status").splitlines()
    return {line.split(":")[0]: line.split(":", 1)[1].split() for line in lines}


def set_freeze(frozen: bool) -> None:
    # A jailer in a frozen cgroup stops half way through a start.
    machine.succeed(
        f"mkdir -p {CGROUP}/vms", f"echo {int(frozen)} > {CGROUP}/vms/cgroup.freeze"
    )


def wait_for_a_vm_process() -> None:
    machine.wait_until_succeeds(
        f'test -n "$(cat {CGROUP}/vms/*/cgroup.procs)"', timeout=60
    )


machine.wait_for_unit("multi-user.target")
exec_start = machine.succeed("systemctl show -p ExecStart --value segno-vmd")
found = re.search(r"argv\[\]=(\S+) serve (\S+)", exec_start)
assert found, exec_start
binary, config_file = found.groups()
config = json.loads(machine.succeed(f"cat {config_file}"))


def import_image(directory: str, name: str = "other") -> str:
    image = machine.succeed(f"segno-vmd import {name} {directory}").strip()
    assert re.fullmatch("sha256:[0-9a-f]{64}", image), image
    return image


def refused_removal(image: str) -> str:
    output = machine.fail(f"segno-vmd remove {image} 2>&1")
    machine.succeed(f"test -e {stored(image)}/manifest.json")
    return output.strip()


def copy_source(directory: str) -> None:
    machine.succeed(f"cp -rL --no-preserve=mode {BOOT_SOURCE} {directory}")


def import_variant(change, name: str = "other") -> str:
    directory = "/var/lib/variant"
    copy_source(directory)
    change(directory)
    image = import_image(directory, name)
    machine.succeed(f"rm -r {directory}")
    return image


def import_with_private_modes() -> str:
    directory = "/var/lib/private-modes"
    copy_source(directory)
    machine.succeed(f"chmod 0600 {directory}/*")
    image = machine.succeed(f"(umask 077; segno-vmd import boot {directory})").strip()
    machine.succeed(f"rm -r {directory}")
    return image


def with_spec(**fields):
    def change(directory: str) -> None:
        spec = json.loads(machine.succeed(f"cat {directory}/image.json"))
        text = shlex.quote(json.dumps(spec | fields))
        machine.succeed(f"echo {text} > {directory}/image.json")

    return change


def add_random_data(directory: str) -> None:
    # The file system ignores what follows it. Random data, because `cp` skips zeros.
    machine.succeed(f"head -c 400M /dev/urandom >> {directory}/data.ext4")


def replace_kernel(directory: str) -> None:
    machine.succeed(f"echo 'This is not a kernel.' > {directory}/vmlinux")


def stored(image: str) -> str:
    return f"{IMAGES}/{image.removeprefix('sha256:')}"


def store_listing() -> list[str]:
    listing = machine.succeed(f"find {IMAGES} -printf '%P %y %m %U\\n'")
    return sorted(listing.splitlines())


BOOT = import_with_private_modes()
# Its copy takes long enough for the test to stop it.
LARGE = import_variant(add_random_data)
BROKEN = import_variant(replace_kernel)
TOO_MUCH_MEMORY = import_variant(with_spec(memoryMib=257))
TOO_MANY_CPUS = import_variant(with_spec(cpus=2))

with subtest("an import sets each mode"):
    expected = [" d 700 0", ".admin.lock f 600 0"]
    expected += [".name-boot f 600 0", ".name-other f 600 0"]
    for image in [BOOT, LARGE, BROKEN, TOO_MUCH_MEMORY, TOO_MANY_CPUS]:
        name = image.removeprefix("sha256:")
        expected += [f"{name} d 700 0", f"{name}/disks d 700 0"]
        for file in ["manifest.json", "kernel", "initrd", "disks/base", "disks/data"]:
            expected.append(f"{name}/{file} f 444 0")
    listing = store_listing()
    assert listing == sorted(expected), listing
    state = machine.succeed("stat -c '%a %U' /var/lib/segno-vmd").strip()
    assert state == "700 root", state

with subtest("the names and modes of the source do not change the ID"):
    assert import_image(BOOT_SOURCE, "boot") == BOOT

with subtest("a hostile image directory leaves the store unchanged"):
    secret = "/var/lib/secret"
    hostile = "/var/lib/hostile"
    machine.succeed(f"echo secret > {secret}", f"chmod 0600 {secret}")

    def refused_import(change, message: str) -> None:
        copy_source(hostile)
        change(hostile)
        before = store_listing()
        output = machine.fail(f"timeout 10 segno-vmd import hostile {hostile} 2>&1")
        assert message in output, (message, output)
        assert store_listing() == before, (message, before)
        machine.succeed(f"rm -r {hostile}")

    def replace_with(command: str):
        def change(directory: str) -> None:
            machine.succeed(f"cd {directory} && rm vmlinux && {command}")

        return change

    def link_to_secret(directory: str) -> None:
        replace_with(f"ln -s {secret} vmlinux")(directory)
        # The control: root can read the secret through the link.
        assert machine.succeed(f"cat {directory}/vmlinux") == "secret\n"

    def name_outside(directory: str) -> None:
        with_spec(kernel="../secret")(directory)
        assert machine.succeed(f"cat {directory}/../secret") == "secret\n"

    refused_import(link_to_secret, "vmlinux: Too many levels of symbolic links")
    refused_import(name_outside, "not the name of a file in the image directory")
    refused_import(replace_with("mkfifo vmlinux"), "vmlinux: not a regular file")
    refused_import(replace_with("true"), "vmlinux: No such file or directory")

with subtest("an invalid image name is refused"):
    before = store_listing()
    output = machine.fail(f"segno-vmd import ../app {BOOT_SOURCE} 2>&1").strip()
    assert output == "segno-vmd: invalid image name: ../app", output
    assert store_listing() == before

with subtest("invalid configuration is refused"):

    def refused_config(change, message: str) -> None:
        bad = json.loads(json.dumps(config))
        change(bad)
        text = shlex.quote(json.dumps(bad))
        machine.succeed(f"echo {text} > {BAD}/config.json")
        status, output = machine.execute(f"timeout 10 {binary} serve {BAD}/config.json 2>&1")
        assert status not in (0, 124), (status, output)
        assert message in output, (message, output)

    machine.succeed(f"mkdir -m 0755 {BAD}")

    # The test shell is not in the cgroup of the service: `load` accepted the file.
    refused_config(lambda bad: None, "not the supervisor cgroup")
    refused_config(lambda bad: bad.update(extra=1), "unknown field")
    refused_config(lambda bad: bad.update(user="nosuchuser"), "unknown user: nosuchuser")
    refused_config(lambda bad: bad.update(user="root"), "must not be root: root")
    refused_config(
        lambda bad: bad.update(user="vm-range"), "in the range of the VMs: vm-range"
    )
    refused_config(lambda bad: bad.pop("maxMemoryMib"), "missing field")
    refused_config(lambda bad: bad.update(maxCpus=33), "cpus is not in 1..=32")

    for key in ["jailer", "firecracker"]:
        copy = f"{BAD}/{key}"
        machine.succeed(f"cp {config[key]} {copy}", f"chmod 0757 {copy}")
        refused_config(
            lambda bad: bad.update({key: copy}), f"{copy}: writable by group or others"
        )
        machine.succeed(f"rm {copy}")

    renamed = f"{BAD}/firecracker-1.18"
    machine.succeed(f"cp {config['firecracker']} {renamed}")
    refused_config(
        lambda bad: bad.update(firecracker=renamed),
        f"{renamed}: the file name is not firecracker",
    )

    machine.succeed(
        f"echo jailer > {BAD}/owned && chown segno {BAD}/owned",
        f"mkdir -m 0755 {BAD}/directory {BAD}/good",
        f"mkdir -m 0777 {BAD}/open && echo jailer > {BAD}/open/jailer",
        f"ln -s {BAD}/open/jailer {BAD}/good/link",
    )
    for path, message in [
        (f"{BAD}/owned", f"{BAD}/owned: not owned by root"),
        (f"{BAD}/directory", f"{BAD}/directory: not a regular file"),
        (f"{BAD}/open/jailer", f"{BAD}/open: writable by group or others"),
        (f"{BAD}/good/link", f"{BAD}/open: writable by group or others"),
    ]:
        refused_config(lambda bad: bad.update(jailer=path), message)

machine.succeed("systemctl start segno-vmd")
wait_for_service()

with subtest("the unit has only the rights that it needs"):
    status = process_status(main_pid())
    assert status["CapBnd"] == ["00000000082000c3"], status["CapBnd"]
    assert status["NoNewPrivs"] == ["1"], status["NoNewPrivs"]
    assert status["Seccomp"] == ["2"], status["Seccomp"]
    # One VM that runs out of memory must not stop the others.
    policy = machine.succeed("systemctl show -p OOMPolicy --value segno-vmd").strip()
    assert policy == "continue", policy

with subtest("refused requests"):
    client = Client()
    for line in [
        '{"request":"reboot"}',
        '{"request":"stop","force":true}',
        {"request": "start", "image": BOOT, "vm": "a", "user": 0},
        {"request": "start", "image": BOOT, "vm": "/tmp/a"},
        {"request": "start", "image": "boot", "vm": "a"},
        {"request": "start", "image": "sha256:../../vms", "vm": "a"},
        '{"request":"delete","vm":"../a"}',
        "not JSON",
        '["stop"]',
    ]:
        client.refused(line, "invalid_request")
    unknown = f"sha256:{'0' * 64}"
    client.refused({"request": "start", "image": unknown, "vm": "a"}, "unknown_image")
    client.refused({"request": "resolve", "name": "unknown"}, "unknown_image")
    client.refused({"request": "resolve", "name": "../app"}, "invalid_request")
    for image in [TOO_MUCH_MEMORY, TOO_MANY_CPUS]:
        client.refused({"request": "start", "image": image, "vm": "a"}, "image_too_large")

    script = (
        "import socket\n"
        "stream = socket.socket(socket.AF_UNIX)\n"
        "stream.settimeout(10)\n"
        f"stream.connect('{SOCKET}')\n"
        "stream.sendall(b'a' * 5000 + b'\\n')\n"
        "answers = stream.makefile('rb')\n"
        "print(answers.readline().decode(), end='')\n"
        "try:\n"
        "    assert answers.readline() == b''\n"
        "except ConnectionResetError:\n"
        "    pass\n"
    )
    output = machine.succeed(f"runuser -u segno -- python3 -c {shlex.quote(script)}")
    assert json.loads(output)["error"]["type"] == "invalid_request", output
    assert_clean()

with subtest("the first start copies the disks"):
    first = Client()
    first.start(BOOT, "kept", restarted=False)
    disks = guest("kept", "cat /mnt/name /sys/block/vda/ro /sys/block/vdb/ro")
    assert disks.split() == ["data", "1", "0"], disks

with subtest("the client user cannot use the image store"):
    for command in [f"ls {IMAGES}", f"cat {stored(BOOT)}/manifest.json"]:
        machine.succeed(command)
        machine.fail(f"runuser -u segno -- {command}")
    for command in [f"import boot {BOOT_SOURCE}", f"remove {TOO_MANY_CPUS}"]:
        output = machine.fail(f"runuser -u segno -- segno-vmd {command} 2>&1")
        assert "root" in output, output
    machine.succeed(f"test -e {stored(TOO_MANY_CPUS)}/manifest.json")
    lock = machine.succeed(f"stat -c %a {IMAGES}/.use.lock").strip()
    assert lock == "600", lock

with subtest("stop keeps the disks and a later start boots from them"):
    guest("kept", "echo kept > /mnt/kept && sync")
    first.stop()
    assert_clean()
    first.start(BOOT, "kept", restarted=True)
    assert guest("kept", "cat /mnt/kept") == "kept"

with subtest("the disks of a VM belong to one image"):
    first.stop()
    error = first.refused(
        {"request": "start", "image": BROKEN, "vm": "kept"}, "image_mismatch"
    )
    assert error["image"] == BOOT, error
    first.start(BOOT, "kept", restarted=True)
    assert guest("kept", "cat /mnt/kept") == "kept"

with subtest("delete"):
    second = Client()
    second.refused({"request": "delete", "vm": "kept"}, "vm_already_running")
    first.stop()
    second.delete("kept")
    machine.succeed(f"test ! -e {STATE}/kept")
    second.delete("kept")
    first.start(BOOT, "kept", restarted=False)
    assert guest("kept", "test -e /mnt/kept || echo gone") == "gone"
    first.stop()
    assert_clean()

with subtest("one VM per connection and per ID, and a limit of VMs"):
    first.start(BOOT, "one", restarted=False)
    first.refused({"request": "start", "image": BOOT, "vm": "two"}, "invalid_request")
    second.refused(
        {"request": "start", "image": BOOT, "vm": "one"}, "vm_already_running"
    )
    second.start(BOOT, "two", restarted=False)
    third = Client()
    third.refused(
        {"request": "start", "image": BOOT, "vm": "three"}, "vm_limit_reached"
    )

pids = {vm: vm_pid(vm) for vm in ["one", "two"]}

with subtest("each VM has its own user ID and no rights"):
    user_ids = {}
    for vm, pid in pids.items():
        status = process_status(pid)
        user_ids[vm] = status["Uid"][0]
        assert status["Uid"] == [user_ids[vm]] * 4, status["Uid"]
        assert status["Gid"] == [user_ids[vm]] * 4, status["Gid"]
        assert 0x70000000 <= int(user_ids[vm]) <= 0x7FFDFFFF, user_ids[vm]
        assert status["CapEff"] == ["0000000000000000"], status["CapEff"]
        assert status["Seccomp"] == ["2"], status["Seccomp"]
    assert user_ids["one"] != user_ids["two"], user_ids

with subtest("a VM sees only its own files"):
    machine.succeed(f'test "$(stat -c %a {STATE})" = 700')
    for vm, pid in pids.items():
        files = machine.succeed(f"find /proc/{pid}/root/ -mindepth 1 -printf '%P\\n'")
        expected = [
            "dev",
            "dev/kvm",
            "dev/net",
            "dev/net/tun",
            "dev/urandom",
            "dev/userfaultfd",
            "disks",
            "disks/base",
            "disks/data",
            "firecracker",
            # The jailer writes it.
            "firecracker.pid",
            "initrd",
            "kernel",
            "run",
            "run/firecracker.socket",
            "vsock",
            "vsock/vsock.sock",
        ]
        assert sorted(files.split()) == expected, files
        data = machine.succeed(f"stat -c '%u %g %a' {STATE}/{vm}/data").split()
        assert data == [user_ids[vm], user_ids[vm], "600"], data

with subtest("shared files are not copied"):
    wanted = machine.succeed(f"stat -c %d:%i {stored(BOOT)}/disks/base")
    for pid in pids.values():
        used = machine.succeed(f"stat -L -c %d:%i /proc/{pid}/root/disks/base")
        assert used == wanted, (used, wanted)
        mounts = machine.succeed(f"cat /proc/{pid}/mountinfo").splitlines()
        options = {line.split()[4]: line.split()[5].split(",") for line in mounts}
        for path in ["/kernel", "/initrd", "/disks/base"]:
            read_only = {"ro", "nosuid", "nodev", "noexec"}
            assert read_only <= set(options[path]), (path, options[path])

with subtest("a VM user reaches no other VM"):

    def as_user_of(vm: str, command: str) -> str:
        uid = user_ids[vm]
        return (
            f"setpriv --reuid={uid} --regid={uid} --clear-groups"
            f" sh -c {shlex.quote(command)}"
        )

    for vm, other in [("one", "two"), ("two", "one")]:
        read_disk = "head -c 1 /proc/{}/root/disks/data > /dev/null"
        # The controls: the same commands work on the VM of the user.
        machine.succeed(as_user_of(vm, f"kill -0 {pids[vm]}"))
        machine.succeed(as_user_of(vm, read_disk.format(pids[vm])))

        machine.fail(as_user_of(vm, f"kill -0 {pids[other]}"))
        machine.fail(as_user_of(vm, read_disk.format(pids[other])))

with subtest("limits of a VM"):
    for pid in pids.values():
        path = machine.succeed(f"cut -d: -f3 /proc/{pid}/cgroup").strip()
        assert path.startswith("/system.slice/segno-vmd.service/vms/"), path
        for file, value in [
            ("memory.max", str((256 + 128) * 1024 * 1024)),
            ("memory.swap.max", "0"),
            ("cpu.max", "100000 100000"),
            ("pids.max", "9"),
        ]:
            found_value = machine.succeed(f"cat /sys/fs/cgroup{path}/{file}").strip()
            assert found_value == value, (file, found_value)

with subtest("a VM has no network"):
    interfaces = guest("one", "ls /sys/class/net")
    assert interfaces == "lo", interfaces

with subtest("only the configured user can connect"):
    vsock = f"{VSOCK}/one/vsock.sock"
    for path in [SOCKET, vsock]:
        machine.fail(f"runuser -u other -- socat -u /dev/null UNIX-CONNECT:{path}")

with subtest("the guest connects out only to existing sockets"):
    # The VM user needs the mode to connect.
    machine.succeed(
        "systemd-run --uid=segno --unit=port-53 /run/current-system/sw/bin/socat"
        f" UNIX-LISTEN:{vsock}_53,fork,mode=0666 SYSTEM:'echo from-host'"
    )
    machine.wait_until_succeeds(f"test -S {vsock}_53")
    answer = guest("one", "socat -u VSOCK-CONNECT:2:53 -")
    assert answer == "from-host", answer
    answer = guest(
        "one", "socat -u VSOCK-CONNECT:2:54 - 2>/dev/null && echo open || echo closed"
    )
    assert answer == "closed", answer
    uid = user_ids["one"]
    machine.fail(
        f"setpriv --reuid={uid} --regid={uid} --clear-groups touch {VSOCK}/one/file"
    )
    machine.succeed("systemctl stop port-53")

with subtest("a symlink in the vsock directory does not lead the guest to the host"):
    # All users can reach the target, so only the jail can stop the guest.
    target = "/run/host-service/socket"
    machine.succeed(
        "mkdir -m 0755 /run/host-service",
        "systemd-run --unit=host-service /run/current-system/sw/bin/socat"
        f" UNIX-LISTEN:{target},fork,mode=0666 SYSTEM:'echo from-host'",
        f"runuser -u segno -- ln -s {target} {vsock}_55",
    )
    machine.wait_until_succeeds(f"test -S {target}")
    answer = machine.succeed(
        as_user_of("one", f"socat -u UNIX-CONNECT:{target} -")
    ).strip()
    assert answer == "from-host", answer

    answer = guest(
        "one", "socat -u VSOCK-CONNECT:2:55 - 2>/dev/null && echo open || echo closed"
    )
    assert answer == "closed", answer
    machine.succeed("systemctl stop host-service")

with subtest("a stop does not follow a symlink in the vsock directory"):
    # The service can write there, so only its own care protects the files.
    canary = "/var/lib/segno-vmd/canary"
    machine.succeed(
        f"mkdir {canary} && touch {canary}/file",
        f"runuser -u segno -- ln -s {canary} {VSOCK}/two/link",
    )
    second.stop()
    machine.succeed(f"test ! -e {VSOCK}/two", f"test -e {canary}/file")
    machine.succeed(f"rm -r {canary}")
    second.start(BOOT, "two", restarted=True)

with subtest("a killed client leaves no VM"):
    second.stop()
    first.kill()
    wait_until_clean()
    answer = second.start_after_kill(BOOT, "one")
    assert answer["restarted"] is True, answer
    second.stop()
    assert_clean()

with subtest("a client that is killed during a start leaves no VM"):
    set_freeze(True)
    client = Client()
    client.post({"request": "start", "image": BOOT, "vm": "half"})
    wait_for_a_vm_process()
    client.assert_unanswered()
    client.kill()
    wait_until_clean(10)
    set_freeze(False)
    answer = second.start_after_kill(BOOT, "half")
    assert answer["restarted"] is False, answer
    second.stop()

with subtest("a start that fails"):
    error = second.refused(
        {"request": "start", "image": BROKEN, "vm": "broken"}, "start_failed"
    )
    # The text file is refused when the guest is started.
    assert error["reason"].startswith("PUT /actions: "), error
    assert error["console"], error
    assert_clean()
    machine.succeed(f"test ! -e {STATE}/broken")

with subtest("a damaged image does not start"):
    kernel = f"{stored(BROKEN)}/kernel"
    machine.succeed(f"chmod 0400 {kernel}")
    error = second.refused(
        {"request": "start", "image": BROKEN, "vm": "damaged"}, "internal"
    )
    # The client does not see the path. The log has it.
    assert error["reason"] == "damaged image: not readable by others", error
    machine.succeed(f"chmod 0444 {kernel}", f"test ! -e {STATE}/damaged")

with subtest("each log line is a JSON event"):
    lines = machine.succeed(
        "journalctl --sync; journalctl -o cat _SYSTEMD_UNIT=segno-vmd.service"
    ).splitlines()
    events = [json.loads(line) for line in lines]
    failed_vms = [event["vm"] for event in events if event["event"] == "start_failed"]
    assert "broken" in failed_vms, events
    damages = [event for event in events if event["event"] == "image_damaged"]
    assert [event["image"] for event in damages] == [BROKEN], events
    assert damages[0]["reason"].startswith(f"{kernel}: "), events

with subtest("a start that takes too long"):
    set_freeze(True)
    before = time.monotonic()
    error = second.refused(
        {"request": "start", "image": BOOT, "vm": "slow"}, "start_failed"
    )
    duration = time.monotonic() - before
    assert 55 <= duration <= 90, (duration, error)
    assert_clean()
    set_freeze(False)
    # The guest never ran, so this is a first start again.
    second.start(BOOT, "slow", restarted=False)
    second.stop()

with subtest("a VM that exits by itself"):
    second.start(BOOT, "exits", restarted=False)
    guest("exits", "reboot -f")
    wait_until_clean()
    second.stop()
    second.start(BOOT, "exits", restarted=True)
    second.stop()
    assert_clean()

with subtest("an image is removed only when no VM needs it"):
    spare = import_variant(with_spec(memoryMib=255))
    in_use = "segno-vmd: disks of these VMs need the image: spare"
    second.start(spare, "spare", restarted=False)
    assert refused_removal(spare) == in_use
    second.stop()
    assert refused_removal(spare) == in_use
    second.delete("spare")

    machine.succeed(f"segno-vmd remove {spare}", f"test ! -e {stored(spare)}")
    second.refused({"request": "start", "image": spare, "vm": "spare"}, "unknown_image")
    output = machine.fail(f"segno-vmd remove {spare} 2>&1").strip()
    assert output == "segno-vmd: the image is not in the store", output

with subtest("a name moves to a new image while the service runs"):
    second.resolves("boot", BOOT)
    old = import_variant(with_spec(memoryMib=252), "moving")
    second.resolves("moving", old)
    new = import_variant(with_spec(memoryMib=251), "moving")
    second.resolves("moving", new)

    machine.succeed(f"segno-vmd remove {old}")
    second.resolves("moving", new)
    machine.succeed(f"segno-vmd remove {new}")
    second.refused({"request": "resolve", "name": "moving"}, "unknown_image")

with subtest("a change of the source after the import does not reach the VM"):
    pid = main_pid()
    source = "/var/lib/changing"
    copy_source(source)
    with_spec(memoryMib=254)(source)
    image = import_image(source)
    machine.succeed(f"for file in {source}/*; do echo changed > $file; done")
    second.start(image, "imported-later", restarted=False)
    assert guest("imported-later", "cat /mnt/name") == "data"
    # The running service must see a new image.
    assert main_pid() == pid
    second.stop()
    second.delete("imported-later")
    machine.succeed(f"segno-vmd remove {image}", f"rm -r {source}")

with subtest("an image without an initrd boots from its read-only disk"):
    image = import_image("/etc/boot-image-without-initrd")
    machine.succeed(f"test ! -e {stored(image)}/initrd")
    second.start(image, "no-initrd", restarted=False)
    # The start does not wait for the guest, so only a command shows that it booted.
    arguments = guest("no-initrd", "cat /proc/cmdline").split()
    assert {"root=/dev/vda", "ro"} <= set(arguments), arguments
    machine.succeed(f"test ! -e /proc/{vm_pid('no-initrd')}/root/initrd")
    second.stop()
    second.delete("no-initrd")
    machine.succeed(f"segno-vmd remove {image}")

with subtest("a killed service leaves no VM"):
    second.start(BOOT, "one", restarted=True)
    third.start(BOOT, "two", restarted=True)
    kill_service()
    wait_until_clean()
    second, third = Client(), Client()
    second.start(BOOT, "one", restarted=True)
    third.start(BOOT, "two", restarted=True)
    second.stop()
    third.stop()
    assert_clean()

with subtest("the service dies during the first start"):
    set_freeze(True)
    second.post({"request": "start", "image": BOOT, "vm": "interrupted"})
    wait_for_a_vm_process()
    second.assert_unanswered()
    kill_service()
    wait_until_clean()
    second = Client()
    second.start(BOOT, "interrupted", restarted=True)
    second.stop()
    assert_clean()

def stop_next_copy() -> None:
    machine.succeed(
        "systemd-run --unit=stop-copy --collect /run/current-system/sw/bin/sh -c"
        " 'until /run/current-system/sw/bin/pkill -STOP -x cp; do :; done'"
    )


def wait_for_the_stopped_copy() -> None:
    machine.wait_until_fails("systemctl is-active stop-copy", timeout=60)


with subtest("a kill during the disk copy"):

    def stop_the_copy(client: Client) -> None:
        stop_next_copy()
        client.post({"request": "start", "image": LARGE, "vm": "large"})
        wait_for_the_stopped_copy()
        machine.succeed(f"test -e {STATE}/.new-large", f"test ! -e {STATE}/large")

    def assert_no_copy() -> None:
        machine.wait_until_succeeds(
            f"! pgrep -x cp && test ! -e {STATE}/.new-large", timeout=30
        )
        machine.succeed(f"test ! -e {STATE}/large")

    client = Client()
    stop_the_copy(client)
    # The disks have no record yet, so only the lock protects the image.
    assert refused_removal(LARGE) == "segno-vmd: a VM is starting, try again"
    client.kill()
    assert_no_copy()

    stop_the_copy(second)
    kill_service()
    assert_no_copy()

    second = Client()
    second.start(LARGE, "large", restarted=False)
    second.stop()
    second.delete("large")
    assert_clean()

with subtest("a kill during an import"):
    source = "/var/lib/killed"
    copy_source(source)
    with_spec(memoryMib=253)(source)
    before = store_listing()

    stop_next_copy()
    # `KillMode=process` keeps the `cp` alive, as a kill from a shell does.
    machine.succeed(
        "systemd-run --unit=import --collect --property=KillMode=process"
        f" /run/current-system/sw/bin/segno-vmd import killed {source}"
    )
    wait_for_the_stopped_copy()
    machine.succeed("systemctl kill -s KILL --kill-whom=main import")
    machine.wait_until_fails("systemctl is-active import", timeout=30)
    machine.succeed("pgrep -x cp", f"ls -d {IMAGES}/.new-*")

    image = import_image(source, "killed")
    machine.succeed(f"rm -r {source}", "pkill -KILL -x cp")
    machine.wait_until_fails("pgrep -x cp", timeout=30)
    machine.succeed(f"segno-vmd remove {image}")
    listing = store_listing()
    assert listing == before, listing

with subtest("a kill at each short stage of a start"):
    TRACE = "/tmp/trace"

    def pause_start(client: Client, vm: str, call: str, when: int, text: str) -> None:
        machine.succeed(
            f"rm -f {TRACE}",
            "systemd-run --unit=trace --collect /run/current-system/sw/bin/strace"
            f" -f -p {main_pid()} -o {TRACE} -e trace={call}"
            f" -e inject={call}:delay_enter=20s:when={when}",
        )
        machine.wait_until_succeeds(
            f"grep -q '^TracerPid:.*[1-9]' /proc/{main_pid()}/status", timeout=30
        )
        client.post({"request": "start", "image": BOOT, "vm": vm})
        machine.wait_until_succeeds(f"grep -q {shlex.quote(text)} {TRACE}", timeout=60)
        # `strace` adds the result only after the call, so the service still waits before it.
        machine.fail(f"grep {shlex.quote(text)} {TRACE} | grep -q ' = '")
        client.assert_unanswered()

    stages = [
        ("mount", "mount", 1, "mount("),
        ("configure", "sendto", 1, "PUT /boot-source"),
        ("handover", "lchown", 1, "lchown("),
        # After the boot source, two disks, the machine and the vsock.
        ("run", "sendto", 6, "PUT /actions"),
    ]
    for stage, call, when, text in stages:
        vm = f"client-{stage}"
        client = Client()
        pause_start(client, vm, call, when, text)
        client.kill()
        wait_until_clean(60)
        machine.succeed("systemctl stop trace")
        second = Client()
        answer = second.start_after_kill(BOOT, vm)
        # Firecracker may have accepted the request, so the guest may have run.
        assert stage == "run" or answer["restarted"] is False, answer
        second.stop()
        assert_clean()

        vm = f"service-{stage}"
        client = Client()
        pause_start(client, vm, call, when, text)
        kill_service()
        wait_until_clean(60)
        machine.succeed("systemctl stop trace || true")
        second = Client()
        second.start(BOOT, vm, restarted=True)
        second.stop()
        assert_clean()

with subtest("the service restarts after many quick kills"):
    machine.succeed(
        "pid() { systemctl show -p MainPID --value segno-vmd; }\n"
        "for _ in $(seq 10); do\n"
        "  old=$(pid)\n"
        "  systemctl kill -s KILL --kill-whom=main segno-vmd\n"
        "  until new=$(pid) && test $new != 0 && test $new != $old; do\n"
        "    sleep 0.1\n"
        "  done\n"
        "done",
        timeout=120,
    )
    wait_for_service()
    second = Client()

with subtest("a stopped service leaves no VM"):
    second.start(BOOT, "one", restarted=True)
    machine.succeed("systemctl stop segno-vmd")
    machine.fail("pgrep -x 'firecracker|jailer'")
    result = machine.succeed("systemctl show -p Result --value segno-vmd").strip()
    assert result == "success", result
