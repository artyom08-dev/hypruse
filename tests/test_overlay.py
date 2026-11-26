from __future__ import annotations

import fcntl
import json
import os
import socket
import threading

from hypruse import journal, overlay, screenshot


def test_disabled_by_default_and_under_dry_run(monkeypatch, tmp_path):
    monkeypatch.setenv("XDG_RUNTIME_DIR", str(tmp_path))
    monkeypatch.delenv("HYPRUSE_OVERLAY", raising=False)
    assert not overlay.enabled()

    monkeypatch.setenv("HYPRUSE_OVERLAY", "1")
    assert overlay.enabled()

    monkeypatch.setenv("HYPRUSE_DRYRUN", "1")
    assert not overlay.enabled()


def test_notify_emits_datagram_and_respects_hide_text(monkeypatch, tmp_path):
    monkeypatch.setenv("XDG_RUNTIME_DIR", str(tmp_path))
    monkeypatch.setenv("HYPRUSE_OVERLAY", "1")
    monkeypatch.setenv("HYPRUSE_AGENT", "Antigravity")
    monkeypatch.setenv("HYPRUSE_OVERLAY_GLIDE_MS", "240")
    overlay.reset_state()

    d = tmp_path / "hypruse"
    d.mkdir()
    sock_path = d / "overlay.sock"

    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as srv:
        srv.bind(str(sock_path))
        srv.settimeout(1.0)

        overlay.notify(
            "click_ui",
            state="acting",
            label="Click · Save",
            x=420,
            y=280,
            rect=[384, 264, 72, 32],
            double=True,
        )
        msg = json.loads(srv.recv(4096).decode("utf-8"))
        assert msg["agent"] == "Antigravity"
        assert msg["tool"] == "click_ui"
        assert msg["state"] == "acting"
        assert msg["label"] == "Click · Save"
        assert msg["x"] == 420.0 and msg["y"] == 280.0
        assert msg["rect"] == [384.0, 264.0, 72.0, 32.0]
        assert msg["double"] is True
        assert msg["glide_ms"] == 240

        monkeypatch.setenv("HYPRUSE_OVERLAY_HIDE_TEXT", "1")
        overlay.notify("type", state="acting", text="super-secret-password")
        msg2 = json.loads(srv.recv(4096).decode("utf-8"))
        assert msg2["text"] == "***"


def test_capture_guard_takes_shared_lock_and_shakes_hands(monkeypatch, tmp_path):
    monkeypatch.setenv("XDG_RUNTIME_DIR", str(tmp_path))
    monkeypatch.setenv("HYPRUSE_OVERLAY", "1")
    overlay.reset_state()

    d = tmp_path / "hypruse"
    d.mkdir()
    sock_path = d / "overlay.sock"
    lock_path = d / "overlay.capture"
    seen: list[str] = []

    def server_loop():
        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as srv:
            srv.bind(str(sock_path))
            srv.settimeout(2.0)
            for _ in range(2):
                data, addr = srv.recvfrom(4096)
                ev = json.loads(data.decode("utf-8"))
                cap = ev.get("capture")
                seen.append(cap)
                if cap == "begin" and addr:
                    srv.sendto(b"empty", addr)

    t = threading.Thread(target=server_loop, daemon=True)
    t.start()

    deadline = 100
    while not sock_path.exists() and deadline > 0:
        deadline -= 1

    with overlay.capture_guard():
        fd = os.open(lock_path, os.O_RDONLY)
        try:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                raise AssertionError("expected capture lock to be held shared")
            except BlockingIOError:
                pass
        finally:
            os.close(fd)

    t.join(timeout=1.0)
    assert seen == ["begin", "end"]


def test_grim_uses_capture_guard(monkeypatch):
    events: list[str] = []

    class FakeGuard:
        def __enter__(self):
            events.append("enter")

        def __exit__(self, *args):
            events.append("exit")

    monkeypatch.setattr(screenshot.shutil, "which", lambda name: "/usr/bin/grim")
    monkeypatch.setattr(overlay, "capture_guard", lambda: FakeGuard())

    class FakeProc:
        returncode = 0
        stdout = b"png-bytes"
        stderr = b""

    monkeypatch.setattr(screenshot.subprocess, "run", lambda *a, **kw: FakeProc())
    out = screenshot._grim(["-o", "eDP-1"])
    assert out == b"png-bytes"
    assert events == ["enter", "exit"]


def test_format_keys_and_locale_labels(monkeypatch):
    assert overlay.format_keys("ctrl+shift+return") == ["Ctrl", "Shift", "Enter"]
    assert overlay.format_keys("super+space") == ["Super", "Space"]
    assert overlay.window_rect({"at": [10, 20], "size": [300, 400]}) == [10.0, 20.0, 300.0, 400.0]
    assert overlay.window_rect({"at": [10, 20], "size": [0, 400]}) is None
    assert overlay.window_rect(None) is None
    assert overlay.short_app_name("org.telegram.desktop") == "Telegram"

    monkeypatch.setenv("LC_ALL", "ru_RU.UTF-8")
    assert overlay.is_russian()
    assert overlay.click_label({"role": "push button", "name": "Save"}, "") == "Нажимаю «Save»"
    assert overlay.scroll_label(0, -5) == "Листаю вниз"
    assert overlay.desktop_label(3) == "Смотрю экран · 3 окна"

    monkeypatch.setenv("LC_ALL", "en_US.UTF-8")
    assert not overlay.is_russian()
    assert overlay.click_label({"role": "push button", "name": "Save"}, "") == "Clicking «Save»"
    assert overlay.scroll_label(0, -5) == "Scrolling down"
    assert overlay.desktop_label(3) == "Checking screen · 3 windows"


def test_notify_encodes_points(monkeypatch, tmp_path):
    monkeypatch.setenv("XDG_RUNTIME_DIR", str(tmp_path))
    monkeypatch.setenv("HYPRUSE_OVERLAY", "1")
    overlay.reset_state()

    d = tmp_path / "hypruse"
    d.mkdir()
    sock_path = d / "overlay.sock"

    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as srv:
        srv.bind(str(sock_path))
        srv.settimeout(1.0)
        overlay.notify(
            "marks",
            state="reading",
            label="Marking Firefox · 2",
            rect=[0, 0, 800, 600],
            points=[[100, 120], [200, 240]],
        )
        msg = json.loads(srv.recv(4096).decode("utf-8"))
        assert msg["points"] == [[100.0, 120.0], [200.0, 240.0]]
        assert msg["rect"] == [0.0, 0.0, 800.0, 600.0]


def test_screenshot_extracts_rect_from_text_content(monkeypatch, tmp_path):
    from hypruse import server

    monkeypatch.setenv("XDG_RUNTIME_DIR", str(tmp_path))
    monkeypatch.setenv("HYPRUSE_OVERLAY", "1")
    monkeypatch.setenv("LC_ALL", "en_US.UTF-8")
    overlay.reset_state()

    d = tmp_path / "hypruse"
    d.mkdir()
    sock_path = d / "overlay.sock"

    class FakeText:
        def __init__(self, text: str):
            self.text = text

    monkeypatch.setattr(
        server,
        "_deliver_capture",
        lambda *a, **kw: [FakeText(json.dumps({"geometry": [10, 20, 1280, 720], "class": "firefox"}))],
    )

    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as srv:
        srv.bind(str(sock_path))
        srv.settimeout(1.0)
        server.screenshot(window="0x123")
        msg = json.loads(srv.recv(4096).decode("utf-8"))
        assert msg["tool"] == "screenshot"
        assert msg["rect"] == [10.0, 20.0, 1280.0, 720.0]
        assert msg["label"] == "Screenshot · Firefox"


def test_background_click_still_animates_visual_cursor_to_coords(monkeypatch, tmp_path):
    from hypruse import a11y, hyprctl, server

    monkeypatch.setenv("XDG_RUNTIME_DIR", str(tmp_path))
    monkeypatch.setenv("HYPRUSE_OVERLAY", "1")
    overlay.reset_state()

    d = tmp_path / "hypruse"
    d.mkdir()
    sock_path = d / "overlay.sock"

    monkeypatch.setattr(a11y, "connect", lambda: object())
    monkeypatch.setattr(a11y, "has_action", lambda *a: True)
    monkeypatch.setattr(a11y, "action_name", lambda *a: "press")
    monkeypatch.setattr(a11y, "current_value", lambda *a: {})
    monkeypatch.setattr(a11y, "do_action", lambda *a: True)
    monkeypatch.setattr(server, "_seat_now", lambda: ("0x1", 1))
    monkeypatch.setattr(server, "_seat_report", lambda s: (True, ""))
    monkeypatch.setattr(hyprctl, "query", lambda what: [{"address": "0xbg", "class": "app"}])
    monkeypatch.setattr(server, "_acted", lambda msg, then, **kw: msg)

    client = {"address": "0xbg", "class": "app", "workspace": {"id": 99, "name": "99"}}
    control = {
        "_svc": "svc",
        "_path": "/obj",
        "role": "push button",
        "name": "Send",
        "_x": 540,
        "_y": 320,
        "_rect": [500, 300, 80, 40],
    }

    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as srv:
        srv.bind(str(sock_path))
        srv.settimeout(1.0)
        server._click_in_background(client, control, "push button 'Send'", "none", False)
        msg = json.loads(srv.recv(4096).decode("utf-8"))
        assert msg["tool"] == "click_ui"
        assert msg["background"] is True
        assert msg["x"] == 540.0 and msg["y"] == 320.0
        assert msg["rect"] == [500.0, 300.0, 80.0, 40.0]
