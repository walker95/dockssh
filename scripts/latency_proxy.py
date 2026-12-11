#!/usr/bin/env python3
"""TCP proxy that adds latency. Stands in for a remote host that is further away.

Usage: latency_proxy.py LISTEN_PORT TARGET_PORT DELAY_MS

Each chunk is delayed by DELAY_MS in each direction, so a round trip costs about
2 * DELAY_MS. Killing the process drops every connection through it, which is how
the tests simulate a host going down.
"""
import asyncio
import sys


async def pipe(reader, writer, delay):
    try:
        while True:
            data = await reader.read(65536)
            if not data:
                break
            if delay:
                await asyncio.sleep(delay)
            writer.write(data)
            await writer.drain()
    except (ConnectionError, asyncio.IncompleteReadError):
        pass
    finally:
        try:
            writer.close()
        except Exception:
            pass


async def handle(client_r, client_w, target_port, delay):
    try:
        server_r, server_w = await asyncio.open_connection("127.0.0.1", target_port)
    except OSError:
        client_w.close()
        return
    await asyncio.gather(
        pipe(client_r, server_w, delay),
        pipe(server_r, client_w, delay),
    )


async def main(listen, target, delay_ms):
    delay = delay_ms / 1000.0
    server = await asyncio.start_server(
        lambda r, w: handle(r, w, target, delay), "127.0.0.1", listen
    )
    print(f"proxy {listen} -> {target} (+{delay_ms} ms) ready", flush=True)
    async with server:
        await server.serve_forever()


if __name__ == "__main__":
    asyncio.run(main(int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3])))
