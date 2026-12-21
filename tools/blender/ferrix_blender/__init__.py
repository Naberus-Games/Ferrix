bl_info = {
    "name": "Ferrix MCP",
    "author": "Ferrix",
    "version": (0, 1, 0),
    "blender": (5, 0, 0),
    "location": "View3D > Sidebar > Ferrix",
    "category": "Development",
}

import json
import os
from pathlib import Path
import secrets
import socket
import tempfile
import time
import bpy
from . import actions

SESSION = Path.home() / ".ferrix-blender" / "session.json"
LIMIT = 524288
_server = None


class Server:
    def __init__(self):
        self.listener = socket.socket()
        self.listener.bind(("127.0.0.1", 0))
        self.listener.listen(8)
        self.listener.setblocking(False)
        self.token = secrets.token_hex(32)
        self.peer = None
        SESSION.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(
            mode="w", dir=SESSION.parent, delete=False
        ) as f:
            json.dump(dict(port=self.listener.getsockname()[1], token=self.token), f)
        os.replace(f.name, SESSION)

    def disconnect(self):
        if self.peer:
            self.peer.close()
        self.peer = None

    def close(self):
        self.disconnect()
        self.listener.close()
        try:
            if json.loads(SESSION.read_text())["token"] == self.token:
                SESSION.unlink()
        except (OSError, ValueError, KeyError):
            pass

    def poll(self):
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
                    req = json.loads(self.data)
                    if not secrets.compare_digest(req.get("token", ""), self.token):
                        raise ValueError("Invalid session")
                    result = actions.call(req["name"], req["args"])
                    self.reply = json.dumps({"value": result}).encode() + b"\n"
                    if len(self.reply) > 1048576:
                        raise ValueError("Response too large")
                except Exception as e:
                    self.reply = json.dumps({"error": str(e)[:1024]}).encode() + b"\n"
                self.deadline = time.monotonic() + 5
            self.reply = self.reply[self.peer.send(self.reply) :]
            if not self.reply:
                self.disconnect()
        except BlockingIOError:
            pass
        except OSError:
            self.disconnect()


def tick():
    if _server:
        _server.poll()
        return 0.025
    return None


def start():
    global _server
    if not _server:
        _server = Server()
        bpy.app.timers.register(tick)


@bpy.app.handlers.persistent
def stop(*_):
    global _server
    if bpy.app.timers.is_registered(tick):
        bpy.app.timers.unregister(tick)
    if _server:
        _server.close()
        _server = None


class FERRIX_OT_toggle(bpy.types.Operator):
    bl_idname = "ferrix.toggle_mcp"
    bl_label = "Toggle Ferrix MCP"

    def execute(self, context):
        if _server:
            stop()
        else:
            start()
        return {"FINISHED"}


class FERRIX_PT_bridge(bpy.types.Panel):
    bl_label = "Ferrix MCP"
    bl_space_type = "VIEW_3D"
    bl_region_type = "UI"
    bl_category = "Ferrix"

    def draw(self, context):
        self.layout.label(
            text=(
                "Connected tools can edit this scene."
                if _server
                else "Allow local tools to edit this scene."
            )
        )
        self.layout.operator(
            "ferrix.toggle_mcp", text="Stop MCP" if _server else "Start MCP"
        )


def register():
    bpy.utils.register_class(FERRIX_OT_toggle)
    bpy.utils.register_class(FERRIX_PT_bridge)
    bpy.app.handlers.load_pre.append(stop)


def unregister():
    stop()
    bpy.app.handlers.load_pre.remove(stop)
    bpy.utils.unregister_class(FERRIX_PT_bridge)
    bpy.utils.unregister_class(FERRIX_OT_toggle)
