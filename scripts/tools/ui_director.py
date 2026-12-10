#!/usr/bin/env python3
"""
XRTranslate UI Director - Remote Automation Client & Screenplay Engine
Zero-dependency, pure Python standard library automation client.

Supports:
1. Python Scripting API (`UIDirector` class)
2. Command-line execution (`python scripts/tools/ui_director.py click "Settings"`)
3. Interactive Director REPL console (`python scripts/tools/ui_director.py repl`)
4. Script playback for automated demo recording (`python scripts/tools/ui_director.py run <script.txt>`)
"""

from __future__ import annotations

import argparse
from contextlib import contextmanager
import json
import socket
import sys
import time
import urllib.error
import urllib.request
from typing import Any, Dict, List, Optional, Union

DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 18920


class UIDirector:
    """Client for controlling the XRTranslate UI via the Remote Director protocol."""

    def __init__(self, host: str = DEFAULT_HOST, port: int = DEFAULT_PORT, timeout: float = 5.0):
        self.base_url = f"http://{host}:{port}/"
        self.timeout = timeout
        self.address = (host, port)
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def _request(
        self,
        name: str,
        arguments: Any = None,
        retries: int = 0,
        retry_delay: float = 0.3,
    ) -> Dict[str, Any]:
        payload = {"name": name, "arguments": arguments or {}}

        data = json.dumps(payload).encode("utf-8")
        req = urllib.request.Request(
            self.base_url,
            data=data,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        last_error = None
        for attempt in range(retries + 1):
            try:
                with self.opener.open(req, timeout=self.timeout) as resp:
                    result_bytes = resp.read()
                    return json.loads(result_bytes.decode("utf-8"))
            except (urllib.error.URLError, OSError) as e:
                last_error = e
                if attempt < retries:
                    time.sleep(retry_delay)
                    continue
            except Exception as e:
                return {"success": False, "message": f"Error: {e}"}

        return {
            "success": False,
            "message": f"Connection to UI Director failed at {self.base_url}: {last_error}",
        }

    def call(self, name: str, arguments: Optional[Dict[str, Any]] = None) -> Dict[str, Any]:
        """Run the same operation as the native CLI and wait for actual completion."""
        result = self._request(name, arguments)
        deadline = time.monotonic() + self.timeout
        while result.get("success") and isinstance(result.get("data"), dict):
            pending = result["data"].get("pending")
            if pending is None:
                if "result" in result["data"]:
                    result["data"] = result["data"]["result"]
                break
            if time.monotonic() >= deadline:
                cancel = result["data"].get("cancel")
                if cancel:
                    self._request(cancel["name"], cancel["arguments"])
                return {"success": False, "message": "Operation timed out"}
            time.sleep(0.02)
            result = self._request(pending["name"], pending["arguments"])
        return result

    def wait_ready(self, timeout: float = 10.0, poll_interval: float = 0.25) -> bool:
        """Wait until the UI Director server is ready and responding."""
        start = time.time()
        while time.time() - start < timeout:
            resp = self._request("ui.pages")
            if resp.get("success"):
                return True
            time.sleep(poll_interval)
        return False

    def status(self) -> Dict[str, Any]:
        """Get application and UI director status."""
        return self.call("ui.pages")

    def get_page(self) -> str:
        """Get the navigation route of the currently visible UI page."""
        resp = self.call("ui.pages")
        if resp.get("success"):
            return resp.get("data", {}).get("location", {}).get("page", "")
        return ""

    def page(self, page_name: str) -> Dict[str, Any]:
        """Navigate to a target page (e.g. 'Translation', 'Settings', 'AudioStudio', 'PromptStudio', 'onboarding:1')."""
        return self.call("ui.page", {"page": page_name})

    def list_elements(self, filter_text: Optional[str] = None) -> List[Dict[str, Any]]:
        """List all discoverable UI components on the current page."""
        elements = []
        offset = 0
        while True:
            resp = self.call("ui.read", {"view": "controls", "filter": filter_text, "offset": offset, "limit": 50})
            if not resp.get("success"):
                return elements
            elements.extend(resp["data"]["controls"])
            offset = resp["data"]["next_offset"]
            if offset is None:
                return elements

    def inspect(self, target: str) -> Dict[str, Any]:
        """Inspect detailed information about a widget by label, index (#0), or hex ID."""
        result = self.call("ui.read", {"target": target})
        if result.get("success"):
            result["data"] = result["data"]["controls"][0]
        return result

    def click(self, target: str) -> Dict[str, Any]:
        """Simulate a click on a button, toggle, or interactive element."""
        return self.call("ui.click", {"target": target})

    def set_value(self, target: str, value: Union[bool, float, int, str]) -> Dict[str, Any]:
        """Set the value of an input field, toggle, checkbox, slider, or combobox."""
        return self.call("ui.set", {"target": target, "value": value})

    def get_value(self, target: str) -> Dict[str, Any]:
        """Get the current value and properties of a UI element."""
        return self.inspect(target)

    def viewport(self, width: int, height: int, scale: float = 1.0) -> Dict[str, Any]:
        """Set the viewport's physical pixels and UI scale for repeatable framing."""
        return self.call("ui.viewport", {"width": width, "height": height, "scale": scale})

    def frame(self) -> tuple[int, int, bytes]:
        """Capture RGBA pixels from the app renderer, excluding desktop and window chrome."""
        with self.opener.open(self.base_url + "frame", timeout=self.timeout) as response:
            width, height = int(response.headers["X-Width"]), int(response.headers["X-Height"])
            pixels = response.read()
        if len(pixels) != width * height * 4:
            raise ValueError("Incomplete viewport frame")
        return width, height, pixels

    @contextmanager
    def capture_frames(self):
        """Yield frame_at(seconds): deterministic UI time on one persistent capture connection.

        Each requested frame is rendered before returning; closing resumes the app's clock.
        Slow machines take longer to record without skipping animation frames.
        """
        with socket.create_connection(self.address, timeout=self.timeout) as connection:
            connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            with connection.makefile("rwb") as stream:
                def frame_at(seconds):
                    stream.write(f"frame {seconds:.9f}\n".encode("ascii"))
                    stream.flush()
                    dimensions = json.loads(stream.readline())
                    width, height = dimensions["width"], dimensions["height"]
                    pixels = stream.read(width * height * 4)
                    if len(pixels) != width * height * 4:
                        raise ValueError("Incomplete viewport frame")
                    return width, height, pixels
                yield frame_at

    def pointer(
        self, x: float, y: float, pressed: Optional[bool] = None, *, button: str = "primary"
    ) -> Dict[str, Any]:
        """Move or press/release at viewport coordinates. Use secondary for a context menu."""
        args: Dict[str, Any] = {"x": x, "y": y, "pressed": pressed}
        if button != "primary":
            args["button"] = button
        return self.call("ui.pointer", args)

    def text(self, text: str) -> Dict[str, Any]:
        """Type into the focused widget without using the desktop keyboard."""
        return self.call("ui.input", {"text": text})

    def audio_file(self, path: Optional[str]) -> Dict[str, Any]:
        """Arm/replay a single-source capture file; None clears the file override."""
        return self.call("translation.audio_input", {"path": path})

    def scroll(self, x: float, y: float, delta: float) -> Dict[str, Any]:
        """Scroll inside the app; negative delta moves content upward."""
        return self.call("ui.scroll", {"x": x, "y": y, "delta": delta})

    def wait(self, seconds: float) -> None:
        """Pause execution for a given number of seconds."""
        time.sleep(seconds)

    def wait_element(self, target: str, timeout: float = 10.0, poll_interval: float = 0.2) -> bool:
        """Wait until a specific element appears on screen."""
        start = time.time()
        while time.time() - start < timeout:
            for elem in self.list_elements():
                label = elem.get("label", "")
                id_hex = elem.get("id_hex", "")
                idx_str = f"#{elem.get('index')}"
                if (
                    target.lower() in label.lower()
                    or target == idx_str
                    or target.lower() == id_hex.lower()
                ):
                    return True
            time.sleep(poll_interval)
        return False

    def wait_page(self, page_name: str, timeout: float = 10.0, poll_interval: float = 0.2) -> bool:
        """Wait until a specific page becomes active."""
        start = time.time()
        while time.time() - start < timeout:
            current = self.get_page()
            if page_name.lower() in current.lower():
                return True
            time.sleep(poll_interval)
        return False


def run_screenplay_script(director: UIDirector, script_path: str) -> None:
    """Execute a director script line-by-line."""
    with open(script_path, "r", encoding="utf-8") as f:
        lines = f.readlines()

    for line_no, raw_line in enumerate(lines, 1):
        line = raw_line.strip()
        if not line or line.startswith("#") or line.startswith("//"):
            continue

        print(f"[{line_no}] > {line}")
        parts = line.split(maxsplit=2)
        cmd = parts[0].lower()

        if cmd == "page" and len(parts) >= 2:
            resp = director.page(parts[1])
            print(f"  -> {resp.get('message')}")
        elif cmd == "click" and len(parts) >= 2:
            target = parts[1] if len(parts) == 2 else f"{parts[1]} {parts[2]}"
            # Strip quotes if wrapped
            if (target.startswith('"') and target.endswith('"')) or (
                target.startswith("'") and target.endswith("'")
            ):
                target = target[1:-1]
            resp = director.click(target)
            print(f"  -> {resp.get('message')}")
        elif cmd == "set" and len(parts) >= 3:
            target = parts[1]
            if (target.startswith('"') and target.endswith('"')) or (
                target.startswith("'") and target.endswith("'")
            ):
                target = target[1:-1]
            val_str = parts[2]
            if val_str.lower() == "true":
                val = True
            elif val_str.lower() == "false":
                val = False
            else:
                try:
                    val = float(val_str)
                except ValueError:
                    val = val_str
            resp = director.set_value(target, val)
            print(f"  -> {resp.get('message')}")
        elif cmd in ("wait", "sleep") and len(parts) >= 2:
            try:
                sec = float(parts[1])
                print(f"  -> Waiting {sec}s...")
                time.sleep(sec)
            except ValueError:
                print(f"  -> Invalid wait duration: {parts[1]}")
        elif cmd == "wait_element" and len(parts) >= 2:
            target = parts[1]
            found = director.wait_element(target, timeout=10.0)
            print(f"  -> Element found: {found}")
        elif cmd == "list":
            elems = director.list_elements()
            print(f"  -> {len(elems)} elements found on page:")
            for e in elems:
                print(
                    f"     #{e['index']} [{e['kind']}] \"{e['label']}\" value={e.get('value')} enabled={e.get('enabled')}"
                )
        else:
            print(f"  -> Unknown command: {line}")


def repl(director: UIDirector) -> None:
    """Run an interactive director shell."""
    print("==================================================")
    print(" XRTranslate UI Director - Interactive Console")
    print(" Type 'help' for available commands, 'exit' to quit.")
    print("==================================================")

    while True:
        try:
            line = input("director> ").strip()
        except (EOFError, KeyboardInterrupt):
            print()
            break

        if not line:
            continue
        if line.lower() in ("exit", "quit"):
            break
        if line.lower() == "help":
            print("Commands:")
            print("  status                  - Check UI server status")
            print("  page <name>             - Switch page (Translation, Settings, AudioStudio, PromptStudio, onboarding:1)")
            print("  get_page                - Print current active page")
            print("  list [filter]           - List widgets on current page")
            print("  inspect <target>        - Show widget details by label or #index")
            print("  click <target>          - Click button/widget by label or #index")
            print("  set <target> <value>    - Set value (bool, number, or string)")
            print("  get <target>            - Read value of widget")
            print("  wait <seconds>          - Sleep for given seconds")
            print("  run <script.txt>        - Execute a director script file")
            continue

        if line.lower().startswith("run "):
            path = line[4:].strip()
            run_screenplay_script(director, path)
            continue

        parts = line.split(maxsplit=2)
        cmd = parts[0].lower()
        if cmd == "status":
            print(json.dumps(director.status(), indent=2, ensure_ascii=False))
        elif cmd == "get_page":
            print(f"Current page: {director.get_page()}")
        elif cmd == "page" and len(parts) >= 2:
            print(json.dumps(director.page(parts[1]), indent=2, ensure_ascii=False))
        elif cmd == "list":
            filter_text = parts[1] if len(parts) > 1 else None
            elems = director.list_elements(filter_text)
            print(f"Page '{director.get_page()}' ({len(elems)} elements):")
            for e in elems:
                val = e.get("value")
                val_repr = f" = {val}" if val not in (None, "None", {}) else ""
                print(
                    f"  #{e['index']:<3} [{e['kind']:<10}] \"{e['label']}\"{val_repr} (id: {e['id_hex'][:8]}...)"
                )
        elif cmd == "inspect" and len(parts) >= 2:
            print(json.dumps(director.inspect(parts[1]), indent=2, ensure_ascii=False))
        elif cmd == "click" and len(parts) >= 2:
            target = line[len("click ") :].strip()
            if (target.startswith('"') and target.endswith('"')) or (
                target.startswith("'") and target.endswith("'")
            ):
                target = target[1:-1]
            print(json.dumps(director.click(target), indent=2, ensure_ascii=False))
        elif cmd == "get" and len(parts) >= 2:
            target = line[len("get ") :].strip()
            print(json.dumps(director.get_value(target), indent=2, ensure_ascii=False))
        elif cmd == "set" and len(parts) >= 3:
            target = parts[1]
            if (target.startswith('"') and target.endswith('"')) or (
                target.startswith("'") and target.endswith("'")
            ):
                target = target[1:-1]
            val_str = parts[2]
            if val_str.lower() == "true":
                val = True
            elif val_str.lower() == "false":
                val = False
            else:
                try:
                    val = float(val_str)
                except ValueError:
                    val = val_str
            print(json.dumps(director.set_value(target, val), indent=2, ensure_ascii=False))
        elif cmd == "wait" and len(parts) >= 2:
            time.sleep(float(parts[1]))
            print(f"Waited {parts[1]}s")
        else:
            print(f"Unknown command: {line}. Type 'help' for usage.")


def main() -> None:
    parser = argparse.ArgumentParser(description="XRTranslate UI Director Automation Client")
    parser.add_argument("--host", default=DEFAULT_HOST, help="Director server host")
    parser.add_argument("--port", type=int, default=DEFAULT_PORT, help="Director server port")

    subparsers = parser.add_subparsers(dest="action")

    # repl
    subparsers.add_parser("repl", help="Start interactive Director shell")

    # status
    subparsers.add_parser("status", help="Get UI status")

    # get_page
    subparsers.add_parser("get_page", help="Get active UI page")

    # page
    page_p = subparsers.add_parser("page", help="Navigate to page")
    page_p.add_argument("name", help="Page name (e.g. Translation, Settings, AudioStudio)")

    # list
    list_p = subparsers.add_parser("list", help="List UI components")
    list_p.add_argument("--filter", "-f", help="Filter by label or kind")

    # inspect
    inspect_p = subparsers.add_parser("inspect", help="Inspect element")
    inspect_p.add_argument("target", help="Label, index (#0), or hex ID")

    # click
    click_p = subparsers.add_parser("click", help="Click element")
    click_p.add_argument("target", help="Label, index (#0), or hex ID")

    # set
    set_p = subparsers.add_parser("set", help="Set element value")
    set_p.add_argument("target", help="Target element")
    set_p.add_argument("value", help="Value to set")

    # get
    get_p = subparsers.add_parser("get", help="Get element value")
    get_p.add_argument("target", help="Target element")

    # wait_ready
    wait_p = subparsers.add_parser("wait_ready", help="Wait until UI Director server is ready")
    wait_p.add_argument("--timeout", type=float, default=10.0, help="Timeout in seconds")

    # run script
    run_p = subparsers.add_parser("run", help="Run a screenplay script file")
    run_p.add_argument("script_file", help="Path to script file")

    args = parser.parse_args()

    director = UIDirector(host=args.host, port=args.port)

    if args.action == "repl" or args.action is None:
        repl(director)
    elif args.action == "status":
        print(json.dumps(director.status(), indent=2, ensure_ascii=False))
    elif args.action == "get_page":
        print(f"Page: {director.get_page()}")
    elif args.action == "page":
        print(json.dumps(director.page(args.name), indent=2, ensure_ascii=False))
    elif args.action == "list":
        elems = director.list_elements(args.filter)
        print(f"Page '{director.get_page()}' ({len(elems)} elements):")
        for e in elems:
            val = e.get("value")
            val_repr = f" = {val}" if val not in (None, "None", {}) else ""
            print(
                f"  #{e['index']:<3} [{e['kind']:<10}] \"{e['label']}\"{val_repr} (id: {e['id_hex'][:8]}...)"
            )
    elif args.action == "inspect":
        print(json.dumps(director.inspect(args.target), indent=2, ensure_ascii=False))
    elif args.action == "click":
        print(json.dumps(director.click(args.target), indent=2, ensure_ascii=False))
    elif args.action == "set":
        val_str = args.value
        if val_str.lower() == "true":
            val = True
        elif val_str.lower() == "false":
            val = False
        else:
            try:
                val = float(val_str)
            except ValueError:
                val = val_str
        print(json.dumps(director.set_value(args.target, val), indent=2, ensure_ascii=False))
    elif args.action == "get":
        print(json.dumps(director.get_value(args.target), indent=2, ensure_ascii=False))
    elif args.action == "wait_ready":
        ready = director.wait_ready(timeout=args.timeout)
        print(json.dumps({"success": ready, "message": "Server is ready" if ready else "Timeout waiting for server"}))
        if not ready:
            sys.exit(1)
    elif args.action == "run":
        if not director.wait_ready(timeout=5.0):
            print("Warning: UI Director server did not respond before script start. Attempting anyway...")
        run_screenplay_script(director, args.script_file)


if __name__ == "__main__":
    main()
