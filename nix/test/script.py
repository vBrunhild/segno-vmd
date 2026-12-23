import json
import re
import shlex
import time

SOCKET = "/run/segno-vmd/vmd.sock"
VSOCK = "/run/segno-vmd/vsock"
STATE = "/var/lib/segno-vmd/vms"
CGROUP = "/sys/fs/cgroup/system.slice/segno-vmd.service"
BAD = "/var/lib/bad-config"

# Succeeds when nothing of a VM is left. The mounts are only visible to the service.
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
    """A connection to the service, like the one of the worker."""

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
        """Sends a request and does not wait for the answer."""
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

    def start(self, image: str, vm: str, restarted: bool) -> None:
        answer = self.send({"request": "start", "image": image, "vm": vm})
        expected = {
            "ok": True,
            "vsock": f"{VSOCK}/{vm}/vsock.sock",
            "restarted": restarted,
        }
        assert answer == expected, answer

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
        """This is a killed worker."""
        machine.succeed(f"systemctl kill -s KILL {self.unit}")


def guest(vm: str, command: str) -> str:
    return machine.succeed(
        f"runuser -u segno -- guest-run {VSOCK}/{vm}/vsock.sock {shlex.quote(command)}"
    ).strip()


def was_restored(vm: str) -> bool:
    # The snapshot contains /tmp/warm. A boot starts with an empty /tmp.
    answer = guest(vm, "test -e /tmp/warm && echo restored || echo booted")
    assert answer in ("restored", "booted"), answer
    return answer == "restored"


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
found = re.search(r"argv\[\]=(\S+) (\S+)", exec_start)
assert found, exec_start
binary, config_file = found.groups()
config = json.loads(machine.succeed(f"cat {config_file}"))

with subtest("make the snapshot"):
    machine.succeed(f"unshare --mount make-snapshot {config_file}")
    # The file system ignores what follows it. Random data, because `cp` skips zeros.
    machine.succeed(
        "cd /var/lib/fixtures && cp data large && head -c 400M /dev/urandom >> large"
    )

with subtest("invalid configuration is refused"):

    def refused_config(change, message: str) -> None:
        bad = json.loads(json.dumps(config))
        change(bad)
        text = shlex.quote(json.dumps(bad))
        machine.succeed(f"echo {text} > {BAD}/config.json")
        status, output = machine.execute(f"timeout 10 {binary} {BAD}/config.json 2>&1")
        assert status not in (0, 124), (status, output)
        assert message in output, (message, output)

    def replaced(keys: list, path: str):
        def change(bad: dict) -> None:
            for key in keys[:-1]:
                bad = bad[key]
            bad[keys[-1]] = path

        return change

    machine.succeed(f"mkdir -m 0755 {BAD}")

    # The test shell is not in the cgroup of the service: `load` accepted the file.
    refused_config(lambda bad: None, "not the supervisor cgroup")
    refused_config(lambda bad: bad.update(extra=1), "unknown field")
    refused_config(lambda bad: bad.update(user="nosuchuser"), "unknown user: nosuchuser")
    refused_config(lambda bad: bad.update(user="root"), "must not be root: root")
    refused_config(
        lambda bad: bad.update(user="vm-range"), "in the range of the VMs: vm-range"
    )
    refused_config(
        replaced(["images", "boot", "writeDisks", 0, "name"], "a-b"),
        "invalid disk name: a-b",
    )

    paths = [
        ["jailer"],
        ["firecracker"],
        ["images", "boot", "kernel"],
        ["images", "boot", "initrd"],
        ["images", "boot", "readOnlyDisks", 0, "path"],
        ["images", "boot", "writeDisks", 0, "path"],
        ["images", "warm", "snapshot", "state"],
        ["images", "warm", "snapshot", "memory"],
    ]
    for number, keys in enumerate(paths):
        source = config
        for key in keys:
            source = source[key]
        name = source.rsplit("/", 1)[1]
        copy = f"{BAD}/{number}/{name}"
        machine.succeed(
            f"mkdir -m 0755 {BAD}/{number}",
            f"cp {source} {copy}",
            f"chmod 0646 {copy}",
        )
        refused_config(replaced(keys, copy), f"{copy}: writable by group or others")
        machine.succeed(f"rm -r {BAD}/{number}")

    renamed = f"{BAD}/firecracker-1.18"
    machine.succeed(f"cp {config['firecracker']} {renamed}")
    refused_config(
        replaced(["firecracker"], renamed), f"{renamed}: the file name is not firecracker"
    )

    kernel = ["images", "boot", "kernel"]
    machine.succeed(
        f"echo kernel > {BAD}/owned && chown segno {BAD}/owned",
        f"echo kernel > {BAD}/private && chmod 0600 {BAD}/private",
        f"mkdir -m 0755 {BAD}/directory {BAD}/good",
        f"mkdir -m 0777 {BAD}/open && echo kernel > {BAD}/open/kernel",
        f"ln -s {BAD}/open/kernel {BAD}/good/link",
    )
    refused_config(replaced(kernel, f"{BAD}/owned"), f"{BAD}/owned: not owned by root")
    refused_config(
        replaced(kernel, f"{BAD}/private"), f"{BAD}/private: not readable by others"
    )
    refused_config(
        replaced(kernel, f"{BAD}/directory"), f"{BAD}/directory: not a regular file"
    )
    writable = f"{BAD}/open: writable by group or others"
    refused_config(replaced(kernel, f"{BAD}/open/kernel"), writable)
    refused_config(replaced(kernel, f"{BAD}/good/link"), writable)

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
        '{"request":"start","image":"boot","vm":"a","user":0}',
        '{"request":"start","image":"boot","vm":"/tmp/a"}',
        '{"request":"delete","vm":"../a"}',
        "not JSON",
        '["stop"]',
    ]:
        client.refused(line, "invalid_request")
    client.refused({"request": "start", "image": "none", "vm": "a"}, "unknown_image")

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

with subtest("start boots an image without a snapshot"):
    first = Client()
    first.start("boot", "cold", restarted=False)
    assert not was_restored("cold")
    disks = guest("cold", "cat /mnt/name /sys/block/vda/ro /sys/block/vdb/ro")
    assert disks.split() == ["data", "1", "0"], disks
    first.stop()
    assert_clean()

with subtest("the first start restores the snapshot"):
    first.start("warm", "warm", restarted=False)
    assert was_restored("warm")

with subtest("stop keeps the disks and a later start boots from them"):
    guest("warm", "echo kept > /mnt/kept && sync")
    first.stop()
    assert_clean()
    first.start("warm", "warm", restarted=True)
    assert guest("warm", "cat /mnt/kept") == "kept"
    assert not was_restored("warm")

with subtest("delete"):
    second = Client()
    second.refused({"request": "delete", "vm": "warm"}, "vm_already_running")
    first.stop()
    second.delete("warm")
    machine.succeed(f"test ! -e {STATE}/warm")
    second.delete("warm")
    first.start("warm", "warm", restarted=False)
    assert was_restored("warm")
    assert guest("warm", "test -e /mnt/kept || echo gone") == "gone"
    first.stop()
    assert_clean()

with subtest("one VM per connection and per ID, and a limit of VMs"):
    first.start("boot", "one", restarted=False)
    first.refused({"request": "start", "image": "boot", "vm": "two"}, "invalid_request")
    second.refused(
        {"request": "start", "image": "boot", "vm": "one"}, "vm_already_running"
    )
    second.start("boot", "two", restarted=False)
    third = Client()
    third.refused(
        {"request": "start", "image": "boot", "vm": "three"}, "vm_limit_reached"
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
            "snapshot",
            "vsock",
            "vsock/vsock.sock",
        ]
        assert sorted(files.split()) == expected, files
        data = machine.succeed(f"stat -c '%u %g %a' {STATE}/{vm}/data").split()
        assert data == [user_ids[vm], user_ids[vm], "600"], data

with subtest("shared files are not copied"):
    source = config["images"]["boot"]["readOnlyDisks"][0]["path"]
    wanted = machine.succeed(f"stat -L -c %d:%i {source}")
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
    second.start("boot", "two", restarted=True)

with subtest("a killed client leaves no VM"):
    second.stop()
    first.kill()
    wait_until_clean()
    second.start("boot", "one", restarted=True)
    second.stop()
    assert_clean()

with subtest("a client that is killed during a start leaves no VM"):
    set_freeze(True)
    client = Client()
    client.post({"request": "start", "image": "boot", "vm": "half"})
    wait_for_a_vm_process()
    # The start is still in progress.
    machine.succeed(f"test ! -s {client.directory}/out")
    client.kill()
    wait_until_clean(10)
    set_freeze(False)
    second.start("boot", "half", restarted=False)
    second.stop()

with subtest("a start that fails"):
    error = second.refused(
        {"request": "start", "image": "broken", "vm": "broken"}, "start_failed"
    )
    # The text file is refused when the guest is started.
    assert error["reason"].startswith("PUT /actions: "), error
    assert error["console"], error
    assert_clean()
    machine.succeed(f"test ! -e {STATE}/broken")

with subtest("each log line is a JSON event"):
    lines = machine.succeed(
        "journalctl --sync; journalctl -o cat _SYSTEMD_UNIT=segno-vmd.service"
    ).splitlines()
    events = [json.loads(line) for line in lines]
    failed_vms = [event["vm"] for event in events if event["event"] == "start_failed"]
    assert "broken" in failed_vms, events

with subtest("a start that takes too long"):
    set_freeze(True)
    before = time.monotonic()
    error = second.refused(
        {"request": "start", "image": "warm", "vm": "slow"}, "start_failed"
    )
    duration = time.monotonic() - before
    assert 55 <= duration <= 90, (duration, error)
    assert_clean()
    set_freeze(False)
    # The guest never ran, so this is a first start again.
    second.start("warm", "slow", restarted=False)
    assert was_restored("slow")
    second.stop()

with subtest("a VM that exits by itself"):
    second.start("boot", "exits", restarted=False)
    guest("exits", "reboot -f")
    wait_until_clean()
    second.stop()
    second.start("boot", "exits", restarted=True)
    second.stop()
    assert_clean()

with subtest("a killed service leaves no VM"):
    second.start("boot", "one", restarted=True)
    third.start("boot", "two", restarted=True)
    kill_service()
    wait_until_clean()
    second, third = Client(), Client()
    second.start("boot", "one", restarted=True)
    third.start("boot", "two", restarted=True)
    second.stop()
    third.stop()
    assert_clean()

with subtest("the service dies during the first start"):
    set_freeze(True)
    second.post({"request": "start", "image": "warm", "vm": "interrupted"})
    wait_for_a_vm_process()
    # The start is still in progress: there is no answer yet.
    machine.succeed(f"test $(wc -l < {second.directory}/out) -eq {second.posted - 1}")
    kill_service()
    wait_until_clean()
    second = Client()
    second.start("warm", "interrupted", restarted=True)
    assert not was_restored("interrupted")
    second.stop()
    assert_clean()

with subtest("a kill during the disk copy"):

    def stop_the_copy(client: Client) -> None:
        machine.succeed(
            "systemd-run --unit=stop-copy --collect /run/current-system/sw/bin/sh -c"
            " 'until /run/current-system/sw/bin/pkill -STOP -x cp; do :; done'"
        )
        client.post({"request": "start", "image": "large", "vm": "large"})
        machine.wait_until_fails("systemctl is-active stop-copy", timeout=60)
        # The copy is not complete.
        machine.succeed(f"test -e {STATE}/.new-large", f"test ! -e {STATE}/large")

    def assert_no_copy() -> None:
        machine.wait_until_succeeds(
            f"! pgrep -x cp && test ! -e {STATE}/.new-large", timeout=30
        )
        machine.succeed(f"test ! -e {STATE}/large")

    client = Client()
    stop_the_copy(client)
    client.kill()
    assert_no_copy()

    stop_the_copy(second)
    kill_service()
    assert_no_copy()

    second = Client()
    second.start("large", "large", restarted=False)
    second.stop()
    second.delete("large")
    assert_clean()

with subtest("a kill at each short stage of a start"):
    TRACE = "/tmp/trace"

    def pause_start(client: Client, vm: str, call: str, when: int, text: str) -> None:
        """Returns while the service waits before the given system call."""
        machine.succeed(
            f"rm -f {TRACE}",
            "systemd-run --unit=trace --collect /run/current-system/sw/bin/strace"
            f" -f -p {main_pid()} -o {TRACE} -e trace={call}"
            f" -e inject={call}:delay_enter=20s:when={when}",
        )
        machine.wait_until_succeeds(
            f"grep -q '^TracerPid:.*[1-9]' /proc/{main_pid()}/status", timeout=30
        )
        client.post({"request": "start", "image": "warm", "vm": vm})
        machine.wait_until_succeeds(f"grep -q {shlex.quote(text)} {TRACE}", timeout=60)
        # The start is still in progress.
        machine.succeed(f"test ! -s {client.directory}/out")

    stages = [
        ("mount", "mount", 1, "mount("),
        ("load", "sendto", 1, "PUT /snapshot/load"),
        ("handover", "lchown", 1, "lchown("),
        ("resume", "sendto", 2, "PATCH /vm"),
    ]
    for stage, call, when, text in stages:
        vm = f"client-{stage}"
        client = Client()
        pause_start(client, vm, call, when, text)
        client.kill()
        wait_until_clean(60)
        machine.succeed("systemctl stop trace")
        second = Client()
        answer = second.send({"request": "start", "image": "warm", "vm": vm})
        assert answer["ok"] is True, answer
        # Firecracker may have accepted the resume, so the guest may have run.
        assert stage == "resume" or answer["restarted"] is False, answer
        second.stop()
        assert_clean()

        vm = f"service-{stage}"
        client = Client()
        pause_start(client, vm, call, when, text)
        kill_service()
        wait_until_clean(60)
        machine.succeed("systemctl stop trace || true")
        second = Client()
        second.start("warm", vm, restarted=True)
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
    second.start("boot", "one", restarted=True)
    machine.succeed("systemctl stop segno-vmd")
    machine.fail("pgrep -x 'firecracker|jailer'")
    result = machine.succeed("systemctl show -p Result --value segno-vmd").strip()
    assert result == "success", result
