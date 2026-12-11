#!/usr/bin/env python3
"""Stand-in for docker.sock, used by the Phase 3 end-to-end tests.

Serves a Unix socket with four behaviours that exercise the relay:

  GET  /_ping            -> 200 "OK"
  GET  /info             -> 200 JSON with ServerVersion and Swarm fields
  POST /upload           -> reads Content-Length bytes, replies with sha256 and length
  GET  /stream?n=N       -> chunked lines, one every 0.2 s (long-lived stream)
  RAW\\n<bytes> then EOF  -> reads until the client half-closes, replies
                            "DONE <count>\\n", then closes (server half-close)

Usage: fake_docker.py <socket-path>
"""
import asyncio
import hashlib
import json
import os
import sys
from urllib.parse import parse_qs, urlsplit


async def read_head(reader):
    head = await reader.readuntil(b"\r\n\r\n")
    lines = head.decode("latin-1").split("\r\n")
    method, target, _ = lines[0].split(" ", 2)
    headers = {}
    for line in lines[1:]:
        if ":" in line:
            k, v = line.split(":", 1)
            headers[k.strip().lower()] = v.strip()
    return method, target, headers


def simple(writer, status, body: bytes, ctype="text/plain"):
    writer.write(
        f"HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\n"
        f"Content-Length: {len(body)}\r\nConnection: close\r\n\r\n".encode()
        + body
    )


async def handle(reader, writer):
    try:
        first = await reader.readline()
        if first == b"RAW\n":
            data = await reader.read()  # until the client half-closes
            writer.write(f"DONE {len(data)}\n".encode())
            await writer.drain()
            return

        # Not RAW: the first line is the start of an HTTP request. Re-parse it.
        rest = await reader.readuntil(b"\r\n\r\n")
        head = first + rest
        lines = head.decode("latin-1").split("\r\n")
        method, target, _ = lines[0].split(" ", 2)
        headers = {}
        for line in lines[1:]:
            if ":" in line:
                k, v = line.split(":", 1)
                headers[k.strip().lower()] = v.strip()

        path = urlsplit(target).path
        if method == "GET" and path == "/_ping":
            simple(writer, "200 OK", b"OK")
        elif method == "GET" and path == "/info":
            info = json.dumps({
                "ServerVersion": "fake-1.0",
                "Swarm": {"LocalNodeState": "inactive", "ControlAvailable": False, "NodeID": ""},
            }).encode()
            simple(writer, "200 OK", info, ctype="application/json")
        elif method == "POST" and path == "/upload":
            length = int(headers.get("content-length", "0"))
            h = hashlib.sha256()
            left = length
            while left:
                chunk = await reader.read(min(left, 1 << 20))
                if not chunk:
                    break
                h.update(chunk)
                left -= len(chunk)
            body = f"{h.hexdigest()} {length - left}\n".encode()
            simple(writer, "200 OK", body)
        elif method == "GET" and path == "/stream":
            n = int(parse_qs(urlsplit(target).query).get("n", ["5"])[0])
            writer.write(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n"
                b"Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
            )
            await writer.drain()
            for i in range(n):
                line = f"line {i}\n".encode()
                writer.write(f"{len(line):x}\r\n".encode() + line + b"\r\n")
                await writer.drain()
                await asyncio.sleep(0.2)
            writer.write(b"0\r\n\r\n")
        else:
            simple(writer, "404 Not Found", b"not found")
        await writer.drain()
    except (asyncio.IncompleteReadError, ConnectionError):
        pass
    finally:
        try:
            writer.close()
        except Exception:
            pass


async def main(path):
    if os.path.exists(path):
        os.unlink(path)
    server = await asyncio.start_unix_server(handle, path=path)
    os.chmod(path, 0o666)
    print(f"fake docker listening on {path}", flush=True)
    async with server:
        await server.serve_forever()


if __name__ == "__main__":
    asyncio.run(main(sys.argv[1]))
