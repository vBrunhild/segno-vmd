"""Runs one shell command in a VM, over the vsock socket of the VM.

Usage: guest-run <vsock path> <command>
"""

import socket
import sys
import time


def connect(path):
    """Waits until the guest listens on port 52."""
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        stream = socket.socket(socket.AF_UNIX)
        stream.settimeout(30)
        try:
            stream.connect(path)
            stream.sendall(b"CONNECT 52\n")
            answer = b""
            while not answer.endswith(b"\n"):
                byte = stream.recv(1)
                if not byte:
                    break
                answer += byte
            if answer.startswith(b"OK "):
                return stream
        except (ConnectionError, FileNotFoundError):
            pass
        stream.close()
        time.sleep(0.1)
    sys.exit(f"the guest does not listen: {path}")


def main():
    path, command = sys.argv[1:]
    with connect(path) as stream:
        stream.sendall(f"{command}\nexit\n".encode())
        try:
            while chunk := stream.recv(4096):
                sys.stdout.buffer.write(chunk)
        except ConnectionResetError:
            # The command ended the VM.
            pass


main()
