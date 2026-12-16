import json
import pathlib
import socket
import struct
import subprocess


def gpu():
    try:
        out = subprocess.run(
            ["nvidia-smi", "--query-gpu=name,memory.total", "--format=csv,noheader,nounits"],
            capture_output=True,
            text=True,
            timeout=20,
            check=True,
        ).stdout
        name, memory = out.strip().splitlines()[0].rsplit(",", 1)
        return name.strip(), int(memory.strip())
    except (OSError, subprocess.SubprocessError, ValueError, IndexError):
        return None, None


def ram_mb():
    try:
        for line in pathlib.Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal:"):
                return int(line.split()[1]) // 1024
    except (OSError, ValueError, IndexError):
        pass
    return None


def is_loopback(packed):
    if len(packed) == 4:
        return packed[0] == 127
    mapped = bytes(10) + b"\xff\xff"
    return packed == bytes(15) + b"\x01" or (packed[:12] == mapped and packed[12] == 127)


def listeners():
    # None means that the table cannot be read, which is different from no listener.
    found = []
    for proto, family in (("tcp", socket.AF_INET), ("tcp6", socket.AF_INET6)):
        try:
            rows = pathlib.Path("/proc/net/" + proto).read_text().splitlines()[1:]
        except FileNotFoundError:
            if proto == "tcp6":
                continue
            return None
        except OSError:
            return None
        for row in rows:
            fields = row.split()
            if fields[3] != "0A":
                continue
            address, port = fields[1].split(":")
            # The kernel prints each 32-bit word of the address in the byte order of the host.
            packed = b"".join(
                struct.pack("=I", int(address[i : i + 8], 16)) for i in range(0, len(address), 8)
            )
            found.append(
                {
                    "proto": proto,
                    "local_addr": socket.inet_ntop(family, packed),
                    "port": int(port, 16),
                    "is_loopback": is_loopback(packed),
                }
            )
    return found


name, vram = gpu()
print(
    json.dumps(
        {"gpu_name": name, "vram_mb": vram, "ram_mb": ram_mb(), "tcp_listeners": listeners()},
        separators=(",", ":"),
    )
)
