#!/usr/bin/env python3
"""Drive examples/hello through WebKitWebDriver: wisp-webview's automation hook.

The driver starts the example with WISP_WEBVIEW_AUTOMATION=1; a WebDriver
click on the page's button goes through wisp.invoke to Rust, and the answer
must show in the page.  Usage: webdriver.py PATH_TO_HELLO
"""
import json
import os
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request

binary = sys.argv[1]
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
base = f"http://127.0.0.1:{port}"


def request(path, data=None, method=None):
    req = urllib.request.Request(base + path, data=json.dumps(data).encode() if data is not None else None,
                                 headers={"Content-Type": "application/json"}, method=method)
    with urllib.request.urlopen(req, timeout=30) as response:
        return json.load(response)["value"]


def wait_for(read, what):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        try:
            value = read()
        except (OSError, urllib.error.URLError):
            value = None
        if value:
            return value
        time.sleep(0.2)
    sys.exit(f"timed out waiting for {what}")


env = dict(os.environ, WISP_WEBVIEW_AUTOMATION="1")
server = subprocess.Popen(["WebKitWebDriver", "--host=local", f"--port={port}"], env=env)
try:
    wait_for(lambda: request("/status")["ready"], "WebKitWebDriver")
    caps = {"browserName": "wisp-webview", "webkitgtk:browserOptions": {"binary": binary}}
    session = request("/session", {"capabilities": {"alwaysMatch": caps}})["sessionId"]
    path = f"/session/{session}"
    js = lambda script: request(path + "/execute/sync", {"script": script, "args": []})
    print("page:", wait_for(lambda: js('return document.readyState === "complete" && location.href'), "the page"))
    button = request(path + "/element", {"using": "css selector", "value": "#greet"})["element-6066-11e4-a52e-4f735466cecf"]
    request(f"{path}/element/{button}/click", {})
    answer = wait_for(lambda: js('return document.getElementById("out").textContent'), "the answer")
    print("answer:", answer)
    assert answer == "Hello, you, from Rust.", answer
    request(path, method="DELETE")
    print("webdriver check passed")
finally:
    server.terminate()
