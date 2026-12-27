"""Loopback 127.0.0.1 non-blocking MCP TCP server and Blender lifecycle hooks."""

from __future__ import annotations

from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import socket
import sys
import tempfile
import time
from typing import Any, Iterator

try:
    import bpy
except ImportError:  # pragma: no cover - pure-Python test environment
    bpy = None  # type: ignore[assignment]

from . import exporter, props


def _resolve_session_path() -> Path:
    override = os.environ.get("FERRIX_BLENDER_SESSION")
    if override:
        return Path(override)
    return Path.home() / ".ferrix-blender" / "session.json"


SESSION = _resolve_session_path()
LIMIT = 524288
MAX_RESPONSE = 1048576

_server: Server | None = None
_in_save_post = False
_save_post_suppressed = 0


def _persistent(fn: Any) -> Any:
    if bpy is not None:
        return bpy.app.handlers.persistent(fn)
    return fn


@contextmanager
def suppress_save_post() -> Iterator[None]:
    """Suppress ``on_save_post`` auto-export during programmatic ``save_mainfile`` calls."""
    global _save_post_suppressed
    _save_post_suppressed += 1
    try:
        yield
    finally:
        _save_post_suppressed = max(0, _save_post_suppressed - 1)


def _current_project_dir() -> str:
    if bpy is None:
        return ""
    scene = getattr(bpy.context, "scene", None)
    if scene is not None and hasattr(scene, "ferrix"):
        raw = str(getattr(scene.ferrix, "project_dir", "") or "").strip()
        if raw:
            if raw.startswith("//"):
                raw = bpy.path.abspath(raw)
            try:
                return str(Path(raw).expanduser().resolve())
            except OSError:
                return raw
    return props.detect_project_dir(getattr(bpy.data, "filepath", ""))


class Server:
    """Loopback non-blocking TCP server polling bounded JSON-line MCP requests on the main thread."""

    def __init__(self) -> None:
        self.listener = socket.socket()
        self.listener.bind(("127.0.0.1", 0))
        self.listener.listen(8)
        self.listener.setblocking(False)
        self.port: int = int(self.listener.getsockname()[1])
        self.token = secrets.token_hex(32)
        self.project_dir = _current_project_dir()
        self.peer: socket.socket | None = None
        self.deadline: float = 0.0
        self.data = bytearray()
        self.reply = b""
        self.write_session_file()

    def write_session_file(self) -> None:
        self.project_dir = _current_project_dir()
        SESSION.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(
            mode="w", encoding="utf-8", dir=SESSION.parent, delete=False
        ) as handle:
            json.dump(
                {
                    "port": self.port,
                    "token": self.token,
                    "project_dir": self.project_dir,
                },
                handle,
            )
            tmp_name = handle.name
        os.replace(tmp_name, SESSION)

    def disconnect(self) -> None:
        if self.peer:
            try:
                self.peer.close()
            except OSError:
                pass
        self.peer = None

    def close(self) -> None:
        self.disconnect()
        try:
            self.listener.close()
        except OSError:
            pass
        try:
            if json.loads(SESSION.read_text(encoding="utf-8"))["token"] == self.token:
                SESSION.unlink()
        except (OSError, ValueError, KeyError):
            pass

    def poll(self) -> None:
        # Nonblocking sockets and one bounded request per tick. All bpy calls
        # stay on Blender's main thread, including operations requiring context.
        try:
            if not self.peer:
                self.peer, _ = self.listener.accept()
                self.peer.setblocking(False)
                self.deadline = time.monotonic() + 5
                self.data = bytearray()
                self.reply = b""
            if time.monotonic() > self.deadline:
                self.disconnect()
                return
            if not self.reply:
                part = self.peer.recv(65536)
                if not part or len(self.data) + len(part) > LIMIT:
                    self.disconnect()
                    return
                self.data.extend(part)
                if b"\n" not in part:
                    return
                try:
                    from . import actions

                    req = json.loads(self.data)
                    if not secrets.compare_digest(req.get("token", ""), self.token):
                        raise ValueError("Invalid session")
                    result = actions.call(req["name"], req["args"])
                    self.reply = json.dumps({"value": result}).encode("utf-8") + b"\n"
                    if len(self.reply) > MAX_RESPONSE:
                        raise ValueError("Response too large")
                except Exception as exc:
                    self.reply = json.dumps({"error": str(exc)[:1024]}).encode("utf-8") + b"\n"
                self.deadline = time.monotonic() + 5
            self.reply = self.reply[self.peer.send(self.reply) :]
            if not self.reply:
                self.disconnect()
        except BlockingIOError:
            pass
        except OSError:
            self.disconnect()


def active_port() -> int | None:
    """Return the active loopback TCP port when the MCP server is running, else None."""
    if _server is None:
        return None
    return _server.port


def refresh_session_file() -> None:
    """Rewrite ``session.json`` with updated ``project_dir`` if the MCP server is running."""
    if _server is not None:
        try:
            _server.write_session_file()
        except OSError:
            pass


def tick() -> float | None:
    if _server:
        _server.poll()
        return 0.025
    return None


def start() -> None:
    global _server
    if not _server:
        _server = Server()
        if bpy is not None:
            bpy.app.timers.register(tick)


@_persistent
def stop(*_: Any) -> None:
    global _server
    if bpy is not None and bpy.app.timers.is_registered(tick):
        bpy.app.timers.unregister(tick)
    if _server:
        _server.close()
        _server = None


@_persistent
def on_save_post(*_: Any) -> None:
    """Run fast incremental scene export on Ctrl+S when ``auto_export_on_save`` is enabled."""
    global _in_save_post
    if bpy is None or _in_save_post or _save_post_suppressed > 0:
        return
    scene = getattr(bpy.context, "scene", None)
    if scene is None or not hasattr(scene, "ferrix"):
        return

    if not scene.ferrix.project_dir:
        detected = props.detect_project_dir(bpy.data.filepath)
        if detected:
            scene.ferrix.project_dir = detected

    refresh_session_file()

    if not scene.ferrix.auto_export_on_save:
        return

    project_dir = _current_project_dir()
    if not project_dir or not Path(project_dir).is_dir():
        return

    _in_save_post = True
    try:
        summary = exporter.export_scene(scene, project_dir, scene_name=None, save_ids=False)
        scene.ferrix.last_export_summary = (
            f"Auto-exported {summary['scene_ron']} "
            f"({summary['entities']} entities, {len(summary['glb_files'])} GLBs)"
        )
    except Exception as exc:
        print(f"WARNING: Ferrix auto-export on save failed: {exc}", file=sys.stderr)
        scene.ferrix.last_export_summary = f"Auto-export failed: {exc}"
    finally:
        _in_save_post = False


@_persistent
def on_load_post(*_: Any) -> None:
    """Sync custom ``ferrix.*`` properties onto UI props and auto-detect project root on file load."""
    if bpy is None:
        return
    for obj in bpy.data.objects:
        if hasattr(obj, "ferrix"):
            props.sync_custom_to_props(obj)
    scene = getattr(bpy.context, "scene", None)
    if scene is not None and hasattr(scene, "ferrix") and not scene.ferrix.project_dir:
        detected = props.detect_project_dir(bpy.data.filepath)
        if detected:
            scene.ferrix.project_dir = detected


def register() -> None:
    if bpy is None:
        return
    if stop not in bpy.app.handlers.load_pre:
        bpy.app.handlers.load_pre.append(stop)
    if on_save_post not in bpy.app.handlers.save_post:
        bpy.app.handlers.save_post.append(on_save_post)
    if on_load_post not in bpy.app.handlers.load_post:
        bpy.app.handlers.load_post.append(on_load_post)


def unregister() -> None:
    stop()
    if bpy is None:
        return
    if stop in bpy.app.handlers.load_pre:
        bpy.app.handlers.load_pre.remove(stop)
    if on_save_post in bpy.app.handlers.save_post:
        bpy.app.handlers.save_post.remove(on_save_post)
    if on_load_post in bpy.app.handlers.load_post:
        bpy.app.handlers.load_post.remove(on_load_post)
