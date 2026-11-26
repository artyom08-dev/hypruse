from __future__ import annotations

import contextlib
import fcntl
import json
import os
import shutil
import socket
import subprocess
import time
from collections.abc import Iterator
from pathlib import Path
from typing import Any

from hypruse import journal

_TRUTHY = {"1", "true", "yes", "on"}
_HIDE_SETTLE = 0.055
_SPAWN_RETRY_COOLDOWN = 10.0

_sock: socket.socket | None = None
_client_agent: str = ""
_spawn_blocked_until: float = 0.0


def enabled() -> bool:
    raw = os.environ.get("HYPRUSE_OVERLAY", "").strip().lower()
    return raw in _TRUTHY and not journal.dry_run()


def hide_text() -> bool:
    return os.environ.get("HYPRUSE_OVERLAY_HIDE_TEXT", "").strip().lower() in {
        "1", "true", "yes", "on",
    }


def glide_ms() -> int | None:
    raw = os.environ.get("HYPRUSE_OVERLAY_GLIDE_MS", "").strip()
    if not raw:
        return None
    try:
        return max(40, min(750, int(raw)))
    except ValueError:
        return None


def is_russian() -> bool:
    for var in ("LC_ALL", "LC_MESSAGES", "LANG"):
        val = os.environ.get(var, "").strip().lower()
        if val:
            return val.startswith("ru")
    return False


def set_client_agent(name: str) -> None:
    global _client_agent
    clean = (name or "").strip()
    if clean:
        _client_agent = clean


def agent_name() -> str:
    override = os.environ.get("HYPRUSE_AGENT", "").strip()
    if override:
        return override
    if _client_agent:
        return _client_agent
    if os.environ.get("ANTIGRAVITY_AGENT") or os.environ.get("AGY_SESSION_ID"):
        return "Antigravity"
    if os.environ.get("CLAUDECODE") or os.environ.get("CLAUDE_CODE_ENTRYPOINT"):
        return "Claude"
    if os.environ.get("CODEX_CI") or os.environ.get("CODEX_THREAD_ID"):
        return "Codex"
    return "Antigravity"


def runtime_dir() -> Path | None:
    xdg = os.environ.get("XDG_RUNTIME_DIR", "").strip()
    if not xdg:
        return None
    return Path(xdg) / "hypruse"


def socket_path() -> Path | None:
    d = runtime_dir()
    return d / "overlay.sock" if d is not None else None


def capture_lock_path() -> Path | None:
    d = runtime_dir()
    return d / "overlay.capture" if d is not None else None


def find_binary() -> str | None:
    explicit = os.environ.get("HYPRUSE_OVERLAY_BIN", "").strip()
    if explicit:
        return explicit if os.access(explicit, os.X_OK) else None
    found = shutil.which("hypruse-overlay")
    if found:
        return found
    local = Path.home() / ".local" / "bin" / "hypruse-overlay"
    if local.is_file() and os.access(local, os.X_OK):
        return str(local)
    sibling = Path(__file__).resolve().parents[2] / "overlay" / "target" / "release" / "hypruse-overlay"
    if sibling.is_file() and os.access(sibling, os.X_OK):
        return str(sibling)
    return None


def _get_socket() -> socket.socket | None:
    global _sock
    if _sock is not None:
        return _sock
    try:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        s.setblocking(False)
        _sock = s
        return _sock
    except OSError:
        return None


def _ensure_daemon(sock_path: Path) -> bool:
    global _spawn_blocked_until
    if time.monotonic() < _spawn_blocked_until:
        return False
    if not (os.environ.get("WAYLAND_DISPLAY") or os.environ.get("HYPRLAND_INSTANCE_SIGNATURE")):
        _spawn_blocked_until = time.monotonic() + _SPAWN_RETRY_COOLDOWN
        return False
    binary = find_binary()
    if not binary:
        _spawn_blocked_until = time.monotonic() + _SPAWN_RETRY_COOLDOWN
        return False
    try:
        sock_path.parent.mkdir(parents=True, exist_ok=True)
        subprocess.Popen(
            [binary],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
    except OSError:
        _spawn_blocked_until = time.monotonic() + _SPAWN_RETRY_COOLDOWN
        return False

    deadline = time.monotonic() + 0.14
    while time.monotonic() < deadline:
        if sock_path.exists():
            return True
        time.sleep(0.015)
    if not sock_path.exists():
        _spawn_blocked_until = time.monotonic() + _SPAWN_RETRY_COOLDOWN
        return False
    return True


def _send(payload: dict[str, Any], *, spawn: bool = False) -> None:
    sock_path = socket_path()
    if sock_path is None:
        return
    sock = _get_socket()
    if sock is None:
        return
    data = json.dumps(payload, separators=(",", ":")).encode("utf-8")
    target = str(sock_path)
    try:
        sock.sendto(data, target)
    except (FileNotFoundError, ConnectionRefusedError):
        if spawn and _ensure_daemon(sock_path):
            with contextlib.suppress(OSError):
                sock.sendto(data, target)
    except OSError:
        pass


def notify(
    tool: str,
    *,
    state: str = "acting",
    label: str = "",
    x: float | None = None,
    y: float | None = None,
    from_x: float | None = None,
    from_y: float | None = None,
    rect: list[float] | tuple[float, float, float, float] | None = None,
    points: list[list[float]] | list[tuple[float, float]] | None = None,
    scroll: list[float] | tuple[float, float] | None = None,
    keys: list[str] | None = None,
    text: str | None = None,
    double: bool = False,
    background: bool = False,
) -> None:
    if not enabled() or not tool:
        return
    payload: dict[str, Any] = {
        "agent": agent_name(),
        "tool": tool,
        "state": state,
    }
    if label:
        payload["label"] = label[:72]
    if x is not None and y is not None:
        payload["x"] = float(x)
        payload["y"] = float(y)
    if from_x is not None and from_y is not None:
        payload["from_x"] = float(from_x)
        payload["from_y"] = float(from_y)
    if rect is not None and len(rect) == 4:
        payload["rect"] = [float(v) for v in rect]
    if points:
        payload["points"] = [
            [float(p[0]), float(p[1])] for p in points[:16] if len(p) == 2
        ]
    if scroll is not None and len(scroll) == 2:
        payload["scroll"] = [float(v) for v in scroll]
    if keys:
        payload["keys"] = [str(k) for k in keys[:8]]
    if text is not None:
        payload["text"] = "***" if hide_text() else text[:120]
    if double:
        payload["double"] = True
    if background:
        payload["background"] = True
    ms = glide_ms()
    if ms is not None:
        payload["glide_ms"] = ms
    _send(payload, spawn=True)


@contextlib.contextmanager
def capture_guard() -> Iterator[None]:
    if not enabled():
        yield
        return
    lock_path = capture_lock_path()
    sock_path = socket_path()
    if lock_path is None or sock_path is None:
        yield
        return

    fd: int | None = None
    try:
        lock_path.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(lock_path, os.O_CREAT | os.O_WRONLY, 0o600)
        fcntl.flock(fd, fcntl.LOCK_SH)
    except OSError:
        if fd is not None:
            with contextlib.suppress(OSError):
                os.close(fd)
            fd = None

    try:
        if sock_path.exists():
            try:
                with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as reply_sock:
                    reply_sock.bind(b"")
                    reply_sock.settimeout(0.12)
                    reply_sock.sendto(b'{"capture":"begin"}', str(sock_path))
                    reply = reply_sock.recv(32)
                    if reply == b"shown":
                        time.sleep(_HIDE_SETTLE)
            except OSError:
                pass
        yield
    finally:
        if fd is not None:
            with contextlib.suppress(OSError):
                fcntl.flock(fd, fcntl.LOCK_UN)
                os.close(fd)
        if sock_path.exists():
            _send({"capture": "end"}, spawn=False)


_MOD_DISPLAY = {
    "ctrl": "Ctrl",
    "control": "Ctrl",
    "control_l": "Ctrl",
    "shift": "Shift",
    "shift_l": "Shift",
    "alt": "Alt",
    "alt_l": "Alt",
    "logo": "Super",
    "super": "Super",
    "super_l": "Super",
    "mod4": "Super",
    "altgr": "AltGr",
    "return": "Enter",
    "escape": "Esc",
    "backspace": "Backspace",
}


def format_keys(combo: str) -> list[str]:
    parts = [p.strip() for p in combo.replace("-", "+").split("+") if p.strip()]
    out: list[str] = []
    for p in parts[:8]:
        low = p.lower()
        out.append(_MOD_DISPLAY.get(low, p.upper() if len(p) == 1 else p.capitalize()))
    return out


def window_rect(client: dict[str, Any] | None) -> list[float] | None:
    if not isinstance(client, dict):
        return None
    at = client.get("at")
    size = client.get("size")
    if (
        isinstance(at, (list, tuple))
        and isinstance(size, (list, tuple))
        and len(at) == 2
        and len(size) == 2
        and float(size[0]) > 0
        and float(size[1]) > 0
    ):
        return [float(at[0]), float(at[1]), float(size[0]), float(size[1])]
    return None


def focused_monitor_rect(snap: dict[str, Any] | None) -> list[float] | None:
    if not isinstance(snap, dict):
        return None
    monitors = snap.get("monitors")
    if not isinstance(monitors, list) or not monitors:
        return None
    mon = next((m for m in monitors if isinstance(m, dict) and m.get("focused")), monitors[0])
    if not isinstance(mon, dict):
        return None
    x = float(mon.get("x", 0.0))
    y = float(mon.get("y", 0.0))
    scale = float(mon.get("scale", 1.0) or 1.0)
    w = float(mon.get("width", 0.0)) / scale
    h = float(mon.get("height", 0.0)) / scale
    if w > 0 and h > 0:
        return [x, y, w, h]
    return None


def short_app_name(raw: str | None) -> str:
    if not raw:
        return ""
    name = raw.strip().rsplit("/", 1)[-1]
    if "." in name and len(name.rsplit(".", 1)[-1]) >= 2:
        parts = [p for p in name.split(".") if p]
        if parts[-1].lower() in {"desktop", "app", "browser", "client"} and len(parts) >= 2:
            name = parts[-2]
        else:
            name = parts[-1]
    return name[:22].capitalize() if name.islower() else name[:22]


def plural_ru(n: int, one: str, few: str, many: str) -> str:
    m100 = abs(n) % 100
    m10 = m100 % 10
    if 11 <= m100 <= 14:
        return many
    if m10 == 1:
        return one
    if 2 <= m10 <= 4:
        return few
    return many


def desktop_label(n_win: int) -> str:
    if is_russian():
        return f"Смотрю экран · {n_win} {plural_ru(n_win, 'окно', 'окна', 'окон')}"
    unit = "window" if n_win == 1 else "windows"
    return f"Checking screen · {n_win} {unit}"


def screenshot_label(*, window: str = "", region: str = "", app_class: str = "") -> str:
    ru = is_russian()
    if window:
        app = short_app_name(app_class)
        if ru:
            return f"Скриншот · {app}" if app else "Скриншот окна"
        return f"Screenshot · {app}" if app else "Window screenshot"
    if region:
        return "Скриншот области" if ru else "Region screenshot"
    return "Скриншот экрана" if ru else "Screen capture"


def ui_label(app_class: str = "", count: int = 0) -> str:
    app = short_app_name(app_class)
    if is_russian():
        base = f"Изучаю {app}" if app else "Изучаю интерфейс"
    else:
        base = f"Inspecting {app}" if app else "Reading UI"
    return f"{base} · {count}" if count else base


def marks_label(app_class: str = "", count: int = 0) -> str:
    app = short_app_name(app_class)
    if is_russian():
        return f"Размечаю {app} · {count}" if app else f"Размечаю кнопки · {count}"
    return f"Marking {app} · {count}" if app else f"Marking controls · {count}"


def pointer_label(action: str, button: str = "left", double: bool = False) -> str:
    ru = is_russian()
    if action == "move":
        return "Навожу курсор" if ru else "Moving cursor"
    if action == "drag":
        return "Перетаскиваю" if ru else "Dragging"
    if double:
        return "Двойной клик" if ru else "Double click"
    if button == "right":
        return "Правый клик" if ru else "Right click"
    if button == "middle":
        return "Средний клик" if ru else "Middle click"
    return "Клик" if ru else "Click"


def click_label(control: dict[str, Any] | None, desc: str, *, double: bool = False) -> str:
    name = ""
    role = ""
    if isinstance(control, dict):
        name = str(control.get("name") or "").strip()
        role = str(control.get("role") or "").strip().lower()
    if not name and desc:
        cleaned = desc.strip()
        if "'" in cleaned:
            name = cleaned.split("'", 1)[1].rsplit("'", 1)[0].strip()
        elif '"' in cleaned:
            name = cleaned.split('"', 1)[1].rsplit('"', 1)[0].strip()
    if len(name) > 26:
        name = name[:25].rstrip() + "…"
    is_field = role in {"text", "entry", "password text", "terminal", "text box", "search box"}
    if is_russian():
        if double:
            return f"Двойной клик · «{name}»" if name else "Двойной клик"
        if is_field:
            return f"Выбираю поле «{name}»" if name else "Выбираю поле ввода"
        return f"Нажимаю «{name}»" if name else "Нажимаю элемент"
    if double:
        return f"Double-clicking «{name}»" if name else "Double click"
    if is_field:
        return f"Focusing «{name}»" if name else "Focusing field"
    return f"Clicking «{name}»" if name else "Clicking control"


def scroll_label(dx: float, dy: float) -> str:
    ru = is_russian()
    if abs(dy) >= abs(dx):
        if dy > 0:
            return "Листаю вверх" if ru else "Scrolling up"
        return "Листаю вниз" if ru else "Scrolling down"
    if dx > 0:
        return "Листаю вправо" if ru else "Scrolling right"
    return "Листаю влево" if ru else "Scrolling left"


def keyboard_label(action: str, formatted_keys: list[str] | None = None) -> str:
    ru = is_russian()
    if action == "type":
        return "Печатаю текст" if ru else "Typing text"
    combo = " + ".join(formatted_keys or [])
    if ru:
        return f"Жму {combo}" if combo else "Нажимаю клавишу"
    return f"Pressing {combo}" if combo else "Pressing key"


def bg_keyboard_label(action: str, cls: str = "", keys: str = "", formatted: list[str] | None = None) -> str:
    app = short_app_name(cls)
    ru = is_russian()
    prefix = "В фоне" if ru else "Background"
    if action == "type":
        if ru:
            return f"{prefix} · печатаю в {app}" if app else f"{prefix} · печатаю"
        return f"{prefix} · typing in {app}" if app else f"{prefix} · typing"
    combo = " + ".join(formatted) if formatted else keys
    return f"{prefix} · {app} ({combo})" if app else f"{prefix} · {combo}"


def bg_click_label(cls: str, control: dict[str, Any] | None, desc: str) -> str:
    app = short_app_name(cls)
    act = click_label(control, desc)
    prefix = "В фоне" if is_russian() else "Background"
    return f"{prefix} · {app}: {act}" if app else f"{prefix} · {act}"


def hypr_label(action: str, *, workspace: str = "", app_class: str = "") -> str:
    ru = is_russian()
    app = short_app_name(app_class)
    if action == "workspace":
        return f"Переключаю стол · {workspace}" if ru else f"Workspace · {workspace}"
    if action == "focus_window":
        if app:
            return f"Переключаюсь на {app}" if ru else f"Switching to {app}"
        return "Переключаюсь на окно" if ru else "Focusing window"
    if action == "move_window":
        return f"Переношу окно на стол {workspace}" if ru else f"Moving window to {workspace}"
    if action == "close_window":
        return "Закрываю окно" if ru else "Closing window"
    if action == "fullscreen":
        return "Меняю полноэкранный режим" if ru else "Toggling fullscreen"
    return "Меняю плавающий режим" if ru else "Toggling floating"


def launch_label(raw_app: str, *, background: bool = False) -> str:
    app = short_app_name(raw_app)
    if is_russian():
        return f"В фоне открываю {app}" if background else f"Открываю {app}"
    return f"Background · opening {app}" if background else f"Opening {app}"


def wait_label(event: str, match: str = "") -> str:
    if is_russian():
        base = {
            "window_open": "Жду открытия окна",
            "window_close": "Жду закрытия окна",
            "workspace": "Жду переключения стола",
            "title_change": "Жду обновления окна",
            "layer_open": "Жду появления меню",
            "layer_close": "Жду закрытия меню",
            "urgent": "Жду уведомления",
            "screencast": "Жду трансляции",
        }.get(event, f"Жду {event}")
    else:
        base = {
            "window_open": "Waiting for window to open",
            "window_close": "Waiting for window to close",
            "workspace": "Waiting for workspace switch",
            "title_change": "Waiting for title update",
            "layer_open": "Waiting for overlay",
            "layer_close": "Waiting for overlay to close",
            "urgent": "Waiting for alert",
            "screencast": "Waiting for screencast",
        }.get(event, f"Waiting for {event}")
    if match:
        clean = match.strip()[:20]
        return f"{base} · {clean}"
    return f"{base}…"


def reset_state() -> None:
    global _sock, _client_agent, _spawn_blocked_until
    if _sock is not None:
        with contextlib.suppress(OSError):
            _sock.close()
    _sock = None
    _client_agent = ""
    _spawn_blocked_until = 0.0
