bl_info = {
    "name": "Ferrix MCP",
    "author": "Ferrix",
    "version": (0, 1, 0),
    "blender": (5, 0, 0),
    "location": "View3D > Sidebar > Ferrix",
    "category": "Development",
}

from . import exporter, props, server, ui, validators
from .server import LIMIT, SESSION, Server, active_port, start, stop, tick

__all__ = [
    "bl_info",
    "LIMIT",
    "SESSION",
    "Server",
    "active_port",
    "exporter",
    "props",
    "register",
    "server",
    "start",
    "stop",
    "tick",
    "ui",
    "unregister",
    "validators",
]


def register() -> None:
    props.register()
    server.register()
    ui.register()


def unregister() -> None:
    ui.unregister()
    server.unregister()
    props.unregister()
