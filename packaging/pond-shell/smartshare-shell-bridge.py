#!/usr/bin/env python3
"""Reactive D-Bus bridge between org.smartshare.Daemon1 and Pond sidebar (Quickshell)."""

import json
import os
import subprocess
import sys
import threading
import time

import gi

from gi.repository import Gio, GLib

DBUS_NAME = "org.smartshare.Daemon1"
DBUS_PATH = "/org/smartshare/Daemon1"
DBUS_IFACE = "org.smartshare.Daemon1"
UI_CONFIG_PATH = os.path.expanduser("~/.config/smartshare/ui.json")
SIDEBAR_CACHE_DIR = os.path.join(
    os.environ.get("XDG_CACHE_HOME") or os.path.expanduser("~/.cache"),
    "smartshare",
)
APPS_AUTO_REFRESH_SEC = 60.0


def _safe_cache_key(val: str) -> bool:
    return bool(val) and len(val) <= 128 and ".." not in val and all(
        ch.isalnum() or ch in "._-" for ch in val
    )


def _sidebar_cache_path(dev_id: str):
    if not _safe_cache_key(dev_id):
        return None
    return os.path.join(SIDEBAR_CACHE_DIR, f"sidebar-{dev_id}.json")


def load_sidebar_cache(dev_id: str):
    path = _sidebar_cache_path(dev_id)
    if not path:
        return [], []
    try:
        with open(path, "r", encoding="utf-8") as f:
            data = json.load(f)
        if not isinstance(data, dict):
            return [], []
        apps = data.get("apps") if isinstance(data.get("apps"), list) else []
        recents = data.get("recent_apps") if isinstance(data.get("recent_apps"), list) else []
        return apps, recents
    except Exception:
        return [], []


def save_sidebar_cache(dev_id: str, apps: list, recent_apps: list):
    path = _sidebar_cache_path(dev_id)
    if not path:
        return
    try:
        os.makedirs(SIDEBAR_CACHE_DIR, exist_ok=True)
        tmp = path + ".tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump({"apps": apps, "recent_apps": recent_apps}, f, separators=(",", ":"))
        os.replace(tmp, path)
    except Exception:
        pass

STREAM_PRESETS = [
    (2, 30, 60, 0, 540),
    (3, 30, 60, 0, 720),
    (5, 60, 50, 0, 720),
    (6, 60, 50, 0, 1080),
]

ASPECT_MODES = [
    (True, 16, 10),
    (True, 4, 3),
    (False, 9, 16),
]


def load_ui_prefs():
    defaults = {
        "stream_preset": 0,
        "aspect_mode": 0,
        "dpi": 160,
        "no_decor": True,
        "desktop_mode": False,
        "pinned_apps": [],
    }
    try:
        with open(UI_CONFIG_PATH, "r", encoding="utf-8") as f:
            data = json.load(f)
        if isinstance(data, dict):
            defaults.update(data)
    except Exception:
        pass
    return defaults


class Bridge:
    def __init__(self):
        self._lock = threading.Lock()
        self._emit_lock = threading.Lock()
        self._bus = None
        self._proxy = None
        self._sub_ids = []
        self._state = {
            "daemon_running": False,
            "devices": [],
            "selected_device_id": "",
            "transports": {},
            "battery": {},
            "recent_apps": [],
            "apps": [],
            "icon_paths": {},
            "call_state": None,
            "call_route_laptop": False,
            "bt_audio": {},
            "call_feedback": "",
            "apps_loaded_for": "",
        }
        self._icon_gen = 0
        self._last_apps_refresh = {}
        self._prev_reachable = {}
        self._refresh_busy = False
        self._refresh_pending = False
        self._refresh_pending_include_apps = False
        self._refresh_pending_force_apps = False
        self._tick_id = 0
        self._loop = GLib.MainLoop()

    def _emit(self):
        with self._lock:
            snap = {
                "daemon_running": self._state["daemon_running"],
                "devices": self._state["devices"],
                "selected_device_id": self._state["selected_device_id"],
                "transports": self._state["transports"],
                "battery": self._state["battery"],
                "recent_apps": self._state["recent_apps"],
                "apps": self._state["apps"],
                "icon_paths": self._state["icon_paths"],
                "call_state": self._state["call_state"],
                "call_route_laptop": self._state["call_route_laptop"],
                "bt_audio": self._state["bt_audio"],
                "call_feedback": self._state["call_feedback"],
            }
        line = json.dumps(snap, separators=(",", ":"))
        with self._emit_lock:
            try:
                sys.stdout.write(line + "\n")
                sys.stdout.flush()
            except BrokenPipeError:
                self._loop.quit()

    def _get_proxy(self):
        if self._proxy is None:
            self._proxy = Gio.DBusProxy.new_for_bus_sync(
                Gio.BusType.SESSION,
                Gio.DBusProxyFlags.NONE,
                None,
                DBUS_NAME,
                DBUS_PATH,
                DBUS_IFACE,
                None,
            )
        return self._proxy

    def _call(self, method: str, sig: str = "", args=(), timeout_ms: int = 8000):
        proxy = self._get_proxy()
        variant = GLib.Variant(f"({sig})", args) if sig else None
        res = proxy.call_sync(method, variant, Gio.DBusCallFlags.NONE, timeout_ms, None)
        unpacked = res.unpack()
        if not unpacked:
            return None
        return unpacked[0] if len(unpacked) == 1 else unpacked

    def _subscribe_signals(self):
        try:
            self._bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
            for name in (
                "DevicesChanged",
                "CallStateChanged",
                "CallAudioRoutingChanged",
                "PhoneBatteryChanged",
                "CrossControlChanged",
            ):
                sid = self._bus.signal_subscribe(
                    DBUS_NAME,
                    DBUS_IFACE,
                    name,
                    DBUS_PATH,
                    None,
                    Gio.DBusSignalFlags.NONE,
                    self._on_signal,
                    name,
                )
                self._sub_ids.append(sid)
            # Re-sync immediately when smartshared starts, restarts, or exits.
            sid = self._bus.signal_subscribe(
                "org.freedesktop.DBus",
                "org.freedesktop.DBus",
                "NameOwnerChanged",
                "/org/freedesktop/DBus",
                DBUS_NAME,
                Gio.DBusSignalFlags.NONE,
                self._on_name_owner_changed,
                None,
            )
            self._sub_ids.append(sid)
        except Exception:
            pass

    def _on_name_owner_changed(self, _conn, _sender, _path, _iface, _signal, params, _data):
        try:
            _name, _old_owner, new_owner = params.unpack()
        except Exception:
            return
        self._proxy = None
        if new_owner:
            self.trigger_refresh(include_apps=True)
        else:
            with self._lock:
                self._state["daemon_running"] = False
            self._emit()
            self._schedule_next_tick()

    def _on_signal(self, _conn, _sender, _path, _iface, _signal, params, sig_name):
        unpacked = params.unpack() if params else ()
        raw = unpacked[0] if unpacked else ""
        if sig_name == "CallStateChanged":
            try:
                call_obj = json.loads(raw) if raw else None
            except Exception:
                call_obj = None
            with self._lock:
                self._state["call_state"] = call_obj
                if not call_obj:
                    self._state["call_feedback"] = ""
            self._emit()
            if call_obj and call_obj.get("device_id"):
                threading.Thread(
                    target=self._refresh_bt_audio,
                    args=(call_obj["device_id"],),
                    daemon=True,
                ).start()
        elif sig_name == "CallAudioRoutingChanged":
            enabled = bool(unpacked[0]) if unpacked else False
            with self._lock:
                self._state["call_route_laptop"] = enabled
            self._emit()
            with self._lock:
                sel = self._state["selected_device_id"]
            if sel:
                threading.Thread(
                    target=self._refresh_bt_audio,
                    args=(sel,),
                    daemon=True,
                ).start()
        elif sig_name == "PhoneBatteryChanged":
            try:
                bat = json.loads(raw)
            except Exception:
                return
            did = bat.get("device_id")
            if did:
                with self._lock:
                    self._state["battery"][did] = bat
                self._emit()
        elif sig_name == "DevicesChanged":
            self.trigger_refresh(include_apps=False)

    def trigger_refresh(self, include_apps=False, force_apps=False):
        with self._lock:
            if self._refresh_busy:
                self._refresh_pending = True
                if include_apps:
                    self._refresh_pending_include_apps = True
                if force_apps:
                    self._refresh_pending_force_apps = True
                return
            self._refresh_busy = True
        threading.Thread(
            target=self._refresh_worker,
            args=(include_apps, force_apps),
            daemon=True,
        ).start()

    def _refresh_one(self, include_apps=False, force_apps=False):
        try:
            paired = json.loads(self._call("ListPairedDevices") or "[]")
            call_state = json.loads(self._call("GetCallState") or "null")
            try:
                call_route_laptop = bool(self._call("GetCallAudioRouting"))
            except Exception:
                call_route_laptop = False
            transports = {}
            batteries = {}
            for dev in paired:
                did = dev["device_id"]
                try:
                    transports[did] = json.loads(
                        self._call("GetTransportStatus", "s", (did,), 4000) or "{}"
                    )
                except Exception:
                    pass
                try:
                    b = json.loads(
                        self._call("GetBatteryStatus", "s", (did,), 3000) or "null"
                    )
                    batteries[did] = b
                except Exception:
                    pass
                try:
                    bt = json.loads(
                        self._call("GetBluetoothCallAudioStatus", "s", (did,), 3000) or "{}"
                    )
                    if bt:
                        with self._lock:
                            self._state["bt_audio"][did] = bt
                except Exception:
                    pass

            with self._lock:
                self._state["daemon_running"] = True
                self._state["devices"] = paired
                self._state["call_state"] = call_state
                self._state["call_route_laptop"] = call_route_laptop
                self._state["transports"] = transports
                valid_ids = [d["device_id"] for d in paired]
                for stale_id in list(self._state["battery"].keys()):
                    if stale_id not in valid_ids:
                        self._state["battery"].pop(stale_id, None)
                for did, b in batteries.items():
                    if b is None:
                        self._state["battery"].pop(did, None)
                    else:
                        self._state["battery"][did] = b

                sel = self._state["selected_device_id"]
                if not sel or sel not in valid_ids:
                    sel = valid_ids[0] if valid_ids else ""
                    self._state["selected_device_id"] = sel
                    cached_apps, cached_recents = load_sidebar_cache(sel) if sel else ([], [])
                    self._state["apps"] = cached_apps
                    self._state["recent_apps"] = cached_recents
                    self._state["icon_paths"] = {}
                    self._state["apps_loaded_for"] = ""
                elif not self._state["apps"] and not self._state["recent_apps"]:
                    cached_apps, cached_recents = load_sidebar_cache(sel)
                    if cached_apps:
                        self._state["apps"] = cached_apps
                    if cached_recents:
                        self._state["recent_apps"] = cached_recents

                mode = (transports.get(sel) or {}).get("mode", "offline")
                reachable = mode in ("usb", "wifi")
                was_reachable = self._prev_reachable.get(sel, False)
                self._prev_reachable[sel] = reachable
                became_reachable = reachable and not was_reachable
                last_apps_ts = self._last_apps_refresh.get(sel, 0.0)
                apps_stale = reachable and (time.monotonic() - last_apps_ts >= APPS_AUTO_REFRESH_SEC)
                need_apps = bool(sel) and (
                    force_apps
                    or include_apps
                    or became_reachable
                    or apps_stale
                    or self._state["apps_loaded_for"] != sel
                )

            self._emit()

            if sel:
                self._refresh_device_details(
                    sel,
                    reachable=reachable,
                    fetch_app_list=need_apps,
                    force_apps=force_apps,
                )
        except Exception:
            self._proxy = None
            with self._lock:
                self._state["daemon_running"] = False
            self._emit()

    def _refresh_worker(self, include_apps=False, force_apps=False):
        try:
            next_inc = include_apps
            next_force = force_apps
            while True:
                self._refresh_one(include_apps=next_inc, force_apps=next_force)
                with self._lock:
                    if not self._refresh_pending:
                        self._refresh_busy = False
                        break
                    self._refresh_pending = False
                    next_inc = self._refresh_pending_include_apps
                    next_force = self._refresh_pending_force_apps
                    self._refresh_pending_include_apps = False
                    self._refresh_pending_force_apps = False
        finally:
            with self._lock:
                self._refresh_busy = False
            GLib.idle_add(self._schedule_next_tick)

    def _recheck_transport(self, dev_id: str):
        try:
            tr = json.loads(self._call("GetTransportStatus", "s", (dev_id,), 3000) or "{}")
        except Exception:
            return
        if not tr:
            return
        with self._lock:
            self._state["transports"][dev_id] = tr
        self._emit()

    def _refresh_device_details(
        self,
        dev_id: str,
        reachable: bool = False,
        fetch_app_list: bool = False,
        force_apps: bool = False,
    ):
        # Always pull cached icons first so UI gets PNGs with zero network latency
        try:
            cached = json.loads(self._call("GetCachedAppIcons", "s", (dev_id,), 3000) or "{}")
        except Exception:
            cached = {}

        if cached:
            with self._lock:
                if self._state["selected_device_id"] == dev_id:
                    self._state["icon_paths"].update(cached)
            self._emit()

        # Skip slow network RPCs when the phone is unreachable unless user explicitly reloads.
        if not reachable and not force_apps:
            return

        recents = []
        any_network_ok = False
        any_network_err = False
        try:
            recents = json.loads(self._call("ListRecentApps", "s", (dev_id,), 6000) or "[]")
            any_network_ok = True
            with self._lock:
                if self._state["selected_device_id"] == dev_id:
                    if recents or not self._state["recent_apps"]:
                        self._state["recent_apps"] = recents
                    apps_to_save = list(self._state["apps"])
                    recents_to_save = list(self._state["recent_apps"])
                else:
                    apps_to_save = None
                    recents_to_save = None
            if apps_to_save is not None:
                save_sidebar_cache(dev_id, apps_to_save, recents_to_save)
            self._emit()
        except Exception:
            any_network_err = True

        apps = None
        if fetch_app_list:
            try:
                raw_apps = json.loads(self._call("ListRemoteApps", "s", (dev_id,), 8000) or "[]")
                any_network_ok = True
                apps = sorted(
                    raw_apps,
                    key=lambda a: (a.get("label") or a.get("package_name") or "").lower(),
                )
                with self._lock:
                    if self._state["selected_device_id"] == dev_id:
                        self._state["apps"] = apps
                        self._state["apps_loaded_for"] = dev_id
                        self._last_apps_refresh[dev_id] = time.monotonic()
                        apps_to_save = list(self._state["apps"])
                        recents_to_save = list(self._state["recent_apps"])
                    else:
                        apps_to_save = None
                        recents_to_save = None
                if apps_to_save is not None:
                    save_sidebar_cache(dev_id, apps_to_save, recents_to_save)
                self._emit()
            except Exception:
                any_network_err = True

        if (any_network_err and reachable) or (any_network_ok and not reachable):
            self._recheck_transport(dev_id)

        if not any_network_ok and not reachable:
            return

        # Fetch missing icons in background batches (recent apps first!)
        with self._lock:
            if self._state["selected_device_id"] != dev_id:
                return
            known_icons = set(self._state["icon_paths"].keys())
            all_apps = apps if apps is not None else self._state["apps"]
            all_recents = recents or self._state["recent_apps"]

        prefs = load_ui_prefs()
        ordered = []
        seen = set()
        for pkg in (
            list(prefs.get("pinned_apps") or [])
            + [a.get("package_name", "") for a in all_recents]
            + [a.get("package_name", "") for a in all_apps]
        ):
            if pkg and pkg not in seen and pkg not in known_icons:
                seen.add(pkg)
                ordered.append(pkg)

        if ordered:
            self._icon_gen += 1
            gen = self._icon_gen
            threading.Thread(
                target=self._fetch_icon_batches,
                args=(dev_id, gen, ordered),
                daemon=True,
            ).start()

    def _fetch_icon_batches(self, dev_id: str, gen: int, packages: list):
        batch_size = 24
        for i in range(0, len(packages), batch_size):
            if gen != self._icon_gen:
                return
            chunk = packages[i:i + batch_size]
            try:
                raw = self._call("FetchAppIcons", "sasu", (dev_id, chunk, 96), 10000)
                got = json.loads(raw or "{}")
            except Exception:
                return
            if got:
                with self._lock:
                    if gen != self._icon_gen or self._state["selected_device_id"] != dev_id:
                        return
                    self._state["icon_paths"].update(got)
                self._emit()

    def _stream_params(self, desktop: bool = False, mirror: bool = False):
        prefs = load_ui_prefs()
        p_idx = int(prefs.get("stream_preset", 0))
        if not (0 <= p_idx < len(STREAM_PRESETS)):
            p_idx = 0
        bitrate, fps, abuf, vbuf, short_side = STREAM_PRESETS[p_idx]
        a_idx = int(prefs.get("aspect_mode", 0))
        if not (0 <= a_idx < len(ASPECT_MODES)):
            a_idx = 0
        flex, rw, rh = ASPECT_MODES[a_idx]
        dpi = int(prefs.get("dpi", 160))
        no_decor = False if desktop else bool(prefs.get("no_decor", True))
        if mirror:
            w, h = short_side, max(int(short_side * 16 / 9), 1600)
        elif rw >= rh:
            h = short_side
            w = (int(round(h * rw / rh)) + 4) // 8 * 8
        else:
            w = short_side
            h = (int(round(w * rh / rw)) + 4) // 8 * 8
        return w, h, dpi, flex, bitrate, fps, abuf, vbuf, no_decor

    def _handle_command(self, line: str):
        line = line.strip()
        if not line:
            return
        try:
            msg = json.loads(line)
        except Exception:
            return
        cmd = msg.get("cmd", "")
        with self._lock:
            dev_id = msg.get("device_id") or self._state["selected_device_id"]

        if cmd == "refresh":
            self.trigger_refresh(include_apps=False)
        elif cmd == "refresh_apps":
            self.trigger_refresh(include_apps=True, force_apps=True)
        elif cmd == "select_device":
            new_id = msg.get("device_id", "")
            with self._lock:
                if new_id and new_id != self._state["selected_device_id"]:
                    self._state["selected_device_id"] = new_id
                    cached_apps, cached_recents = load_sidebar_cache(new_id)
                    self._state["apps"] = cached_apps
                    self._state["recent_apps"] = cached_recents
                    self._state["icon_paths"] = {}
                    self._state["apps_loaded_for"] = ""
            self._emit()
            if new_id:
                self.trigger_refresh(include_apps=True)
        elif cmd in ("launch_app", "mirror", "desktop") and dev_id:
            pkg = "" if cmd in ("mirror", "desktop") else (msg.get("package_name") or "")
            is_desktop = cmd == "desktop"
            is_mirror = cmd == "mirror"
            w, h, dpi, flex, bitrate, fps, abuf, vbuf, no_decor = self._stream_params(
                desktop=is_desktop, mirror=is_mirror
            )

            def launch():
                try:
                    self._call("SetDisplayDpi", "u", (dpi,), 3000)
                    self._call("SetFlexDisplay", "b", (flex,), 3000)
                    self._call(
                        "LaunchRemoteAppEx",
                        "ssuuuuuubb",
                        (dev_id, pkg, w, h, bitrate, fps, abuf, vbuf, no_decor, is_desktop),
                        15000,
                    )
                except Exception:
                    pass

            threading.Thread(target=launch, daemon=True).start()
        elif cmd == "focus_recent" and dev_id:
            pkg = msg.get("package_name") or ""
            did = int(msg.get("display_id") or 0)
            if pkg:
                def run_focus():
                    try:
                        if did > 0:
                            self._call("FocusRecentApp", "ssu", (dev_id, pkg, did), 5000)
                        else:
                            w, h, dpi, flex, bitrate, fps, abuf, vbuf, no_decor = self._stream_params()
                            self._call("SetDisplayDpi", "u", (dpi,), 3000)
                            self._call("SetFlexDisplay", "b", (flex,), 3000)
                            self._call(
                                "LaunchRemoteAppEx",
                                "ssuuuuuubb",
                                (dev_id, pkg, w, h, bitrate, fps, abuf, vbuf, no_decor, False),
                                15000,
                            )
                    except Exception:
                        pass

                threading.Thread(target=run_focus, daemon=True).start()
        elif cmd == "media" and dev_id:
            action = msg.get("action", "play-pause")
            threading.Thread(
                target=lambda: self._safe_call("SendMediaControl", "ss", (dev_id, action)),
                daemon=True,
            ).start()
        elif cmd == "call_action":
            action = msg.get("action", "")
            with self._lock:
                cs = self._state["call_state"]
            target = (cs or {}).get("device_id") or dev_id
            if target and action:
                def run_call_action():
                    try:
                        print(f"SmartShare call_action: target={target} action={action}", file=sys.stderr, flush=True)
                        self._call("SendCallAction", "sss", (target, action, ""), 6000)
                        with self._lock:
                            self._state["call_feedback"] = ""
                        self._emit()
                    except Exception as exc:
                        print(f"SmartShare call_action FAILED: {exc}", file=sys.stderr, flush=True)
                        with self._lock:
                            self._state["call_feedback"] = "Action failed — check phone link"
                        self._emit()

                threading.Thread(target=run_call_action, daemon=True).start()
        elif cmd == "set_call_route_laptop":
            enabled = bool(msg.get("enabled", False))
            with self._lock:
                self._state["call_route_laptop"] = enabled
            self._emit()

            def run_route():
                try:
                    self._call("SetCallAudioRouting", "b", (enabled,), 5000)
                except Exception as exc:
                    print(f"SmartShare set_call_route_laptop FAILED: {exc}", file=sys.stderr, flush=True)
                if dev_id:
                    self._refresh_bt_audio(dev_id)

            threading.Thread(target=run_route, daemon=True).start()
        elif cmd == "connect_bt" and dev_id:
            def run_bt():
                try:
                    res = json.loads(
                        self._call("ConnectBluetoothCallAudio", "s", (dev_id,), 10000) or "{}"
                    )
                    if res:
                        with self._lock:
                            self._state["bt_audio"][dev_id] = res
                        self._emit()
                except Exception as exc:
                    print(f"SmartShare connect_bt FAILED: {exc}", file=sys.stderr, flush=True)

            threading.Thread(target=run_bt, daemon=True).start()
        elif cmd == "open_bt":
            try:
                subprocess.Popen(
                    ["qs", "-c", "pond-shell", "ipc", "call", "settings", "open", "bluetooth"],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    start_new_session=True,
                )
            except Exception:
                pass
        elif cmd == "open_gtk":
            tab = msg.get("tab", "devices")
            exe = os.path.expanduser("~/.local/bin/smartshare-gtk")
            if not os.path.isfile(exe):
                exe = "smartshare-gtk"
            try:
                subprocess.Popen(
                    [exe, "--tab", tab],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    start_new_session=True,
                )
            except Exception:
                pass

    def _refresh_bt_audio(self, dev_id: str):
        try:
            bt = json.loads(
                self._call("GetBluetoothCallAudioStatus", "s", (dev_id,), 3000) or "{}"
            )
            if bt:
                with self._lock:
                    self._state["bt_audio"][dev_id] = bt
                self._emit()
        except Exception:
            pass

    def _safe_call(self, method, sig, args):
        try:
            self._call(method, sig, args, 5000)
        except Exception:
            pass

    def _stdin_reader(self):
        try:
            for line in sys.stdin:
                self._handle_command(line)
        except Exception:
            pass
        GLib.idle_add(self._loop.quit)

    def _schedule_next_tick(self):
        if self._tick_id:
            try:
                GLib.source_remove(self._tick_id)
            except Exception:
                pass
            self._tick_id = 0
        with self._lock:
            sel = self._state["selected_device_id"]
            mode = (self._state["transports"].get(sel) or {}).get("mode", "offline")
            running = self._state["daemon_running"]
        delay = 8 if (running and mode in ("usb", "wifi")) else 15
        self._tick_id = GLib.timeout_add_seconds(delay, self._periodic_tick)
        return False

    def _periodic_tick(self):
        self._tick_id = 0
        self.trigger_refresh(include_apps=False)
        return False

    def run(self):
        self._subscribe_signals()
        self.trigger_refresh(include_apps=True)
        threading.Thread(target=self._stdin_reader, daemon=True).start()
        self._schedule_next_tick()
        self._loop.run()


if __name__ == "__main__":
    Bridge().run()
