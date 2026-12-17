#!/usr/bin/env python
"""Minimal DeskDive MCP client for manual/automated desktop verification.

Usage:
  py -3 deskdive-driver.py observe            # capture screenshot -> out/observe.png
  py -3 deskdive-driver.py click X Y          # normalized 0..1 coordinates
  py -3 deskdive-driver.py clickq "text"      # click by on-screen text query
  py -3 deskdive-driver.py type "text"
  py -3 deskdive-driver.py key ctrl f
  py -3 deskdive-driver.py wait 2
  py -3 deskdive-driver.py status
  py -3 deskdive-driver.py stop
"""

import base64
import json
import os
import subprocess
import sys
import threading
import time

DESKDIVE = os.path.join(
    os.environ.get("LOCALAPPDATA", ""), "DeskDive", "bin", "deskdive.exe"
)
OUT_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "out")
os.makedirs(OUT_DIR, exist_ok=True)


class Mcp:
    def __init__(self):
        self.proc = subprocess.Popen(
            [DESKDIVE, "mcp", "--headless"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            encoding="utf-8",
            bufsize=1,
        )
        self.next_id = 0
        self.lock = threading.Lock()
        self._send("initialize", {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "lightalbum-verify", "version": "1"},
        })

    def _send(self, method, params=None):
        with self.lock:
            self.next_id += 1
            msg = {"jsonrpc": "2.0", "id": self.next_id, "method": method}
            if params is not None:
                msg["params"] = params
            self.proc.stdin.write(json.dumps(msg) + "\n")
            self.proc.stdin.flush()
            return self.next_id

    def call(self, method, params=None, timeout=180):
        rid = self._send(method, params)
        deadline = time.time() + timeout
        while time.time() < deadline:
            line = self.proc.stdout.readline()
            if not line:
                raise RuntimeError("deskdive closed stdout")
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            if msg.get("id") == rid:
                if "error" in msg:
                    raise RuntimeError(json.dumps(msg["error"], ensure_ascii=False))
                return msg.get("result", {})
        raise TimeoutError(method)

    def tool(self, name, arguments, timeout=180):
        return self.call("tools/call", {"name": name, "arguments": arguments}, timeout)

    def close(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()


def content_text(result):
    parts = []
    for item in result.get("content", []):
        if item.get("type") == "text":
            parts.append(item.get("text", ""))
    return "\n".join(parts)


def save_image(result, path):
    for item in result.get("content", []):
        if item.get("type") == "image":
            raw = base64.b64decode(item["data"])
            with open(path, "wb") as fh:
                fh.write(raw)
            return path
    return None


def main(argv):
    if len(argv) < 2:
        print(__doc__)
        return 2
    cmd = argv[1]
    mcp = Mcp()
    try:
        if cmd == "observe":
            res = mcp.tool("desktop_observe", {})
            text = content_text(res)
            path = save_image(res, os.path.join(OUT_DIR, "observe.png"))
            print(text)
            print(f"screenshot: {path}")
            return 0

        if cmd == "status":
            print(json.dumps(mcp.tool("session_status", {}), ensure_ascii=False))
            return 0

        if cmd == "stop":
            print(json.dumps(mcp.tool("session_stop", {}), ensure_ascii=False))
            return 0

        if cmd == "click":
            x, y = float(argv[2]), float(argv[3])
            res = mcp.tool("desktop_act", {
                "action": {"click": {"target": {"point": {"x": x, "y": y}},
                                     "button": "left", "count": 1}}
            })
            print(content_text(res))
            return 0

        if cmd == "dblclick":
            x, y = float(argv[2]), float(argv[3])
            res = mcp.tool("desktop_act", {
                "action": {"click": {"target": {"point": {"x": x, "y": y}},
                                     "button": "left", "count": 2}}
            })
            print(content_text(res))
            return 0

        if cmd == "clickq":
            res = mcp.tool("desktop_act", {
                "action": {"click": {"target": {"query": argv[2]},
                                     "button": "left", "count": 1}}
            })
            print(content_text(res))
            return 0

        if cmd == "type":
            res = mcp.tool("desktop_act", {"action": {"text": argv[2]}})
            print(content_text(res))
            return 0

        if cmd == "key":
            res = mcp.tool("desktop_act", {"action": {"key": {"chord": argv[2:]}}})
            print(content_text(res))
            return 0

        if cmd == "wait":
            secs = int(argv[2]) if len(argv) > 2 else 1
            res = mcp.tool("desktop_act", {
                "action": {"wait": {"secs": secs, "nanos": 0}}
            })
            print(content_text(res))
            return 0

        print(f"unknown command: {cmd}")
        return 2
    finally:
        mcp.close()


if __name__ == "__main__":
    sys.exit(main(sys.argv))
