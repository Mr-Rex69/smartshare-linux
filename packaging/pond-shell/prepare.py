#!/usr/bin/env python3
"""Build a per-session Pond sidebar overlay including SmartShare, layered cleanly over pond-tasks."""
import os
from pathlib import Path
import shutil
import sys
import tempfile

HERE = Path(__file__).resolve().parent
SYSTEM = Path("/etc/xdg/quickshell/pond-shell")
TARGET = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config") / "quickshell/pond-shell"
RUNTIME_BASE = Path(os.environ.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}")
POND_TASKS_RUNTIME = RUNTIME_BASE / "pond-tasks"
RUNTIME = RUNTIME_BASE / "smartshare-shell"


def resolve_base_dir() -> Path:
    """Pick pond-tasks overlay if available, otherwise system pond-shell."""
    if TARGET.is_symlink():
        dest = TARGET.resolve()
        if dest.parent == POND_TASKS_RUNTIME and dest.is_dir():
            return dest
        if dest.parent != RUNTIME and dest.is_dir():
            return dest
    if POND_TASKS_RUNTIME.is_dir():
        candidates = sorted(
            (p for p in POND_TASKS_RUNTIME.iterdir() if p.is_dir() and p.name.startswith("shell-")),
            key=lambda p: p.stat().st_mtime,
            reverse=True,
        )
        if candidates:
            return candidates[0]
    return SYSTEM


def integrate_sidebar(source: str) -> str:
    if "smartshareCard" in source:
        return source

    # 1. Expose live Y coordinate of SmartShare card for popouts / call banner
    y_anchor = "  readonly property real notificationCardCenterY: mainStack.y + notificationCard.y + 24"
    y_replace = (
        y_anchor
        + "\n  readonly property real smartshareCardY: mainStack.y + smartshareCard.y"
    )
    if source.count(y_anchor) != 1:
        raise ValueError("Sidebar.qml missing notificationCardCenterY anchor")
    source = source.replace(y_anchor, y_replace)

    # 2. Close SmartShare popouts when other panels dismiss
    dismiss_anchor = "  function dismissPanels() {"
    dismiss_replace = "  function dismissPanels() {\n    SmartShareState.closePanel();"
    if source.count(dismiss_anchor) != 1:
        raise ValueError("Sidebar.qml missing dismissPanels anchor")
    source = source.replace(dismiss_anchor, dismiss_replace)

    # 3. Blur region registration
    if "backupCard.blurRegion" in source:
        blur_old = "backupCard.blurRegion, controls.blurRegion"
        blur_new = "backupCard.blurRegion, smartshareCard.blurRegion, controls.blurRegion"
    elif "taskCard.blurRegion" in source:
        blur_old = "taskCard.blurRegion, installsCard.blurRegion"
        blur_new = "taskCard.blurRegion, smartshareCard.blurRegion, installsCard.blurRegion"
    else:
        blur_old = "notificationCard.blurRegion, installsCard.blurRegion"
        blur_new = "notificationCard.blurRegion, smartshareCard.blurRegion, installsCard.blurRegion"
    if source.count(blur_old) != 1:
        raise ValueError(f"Sidebar.qml missing blurRegion anchor: {blur_old!r}")
    source = source.replace(blur_old, blur_new)

    # 4. Subtract SmartShare card height from workspacesCard maximumHeight
    ws_anchor = "- (keyboardFeedback.visible ? keyboardFeedback.height + Theme.sidebarCardGap : 0)"
    ws_replace = (
        "- (smartshareCard.visible ? smartshareCard.height + Theme.sidebarCardGap : 0)\n          "
        + ws_anchor
    )
    if source.count(ws_anchor) != 1:
        raise ValueError("Sidebar.qml missing workspacesCard keyboardFeedback anchor")
    source = source.replace(ws_anchor, ws_replace)

    # 5. Subtract SmartShare height from taskCard availableHeight if present
    task_anchor = "      availableHeight: bottomStack.y - mainStack.y - timeCard.height - mediaCard.height"
    if source.count(task_anchor) == 1:
        task_sub = "- keyboardFeedback.height"
        if source.count(task_sub) == 1:
            source = source.replace(
                task_sub,
                "- (smartshareCard.visible ? smartshareCard.height + Theme.sidebarCardGap : 0)\n          - keyboardFeedback.height",
                1,
            )

    # 6. Insert SmartShareCard right below TaskCard (or Notifications if TaskCard absent)
    card_qml = """    SmartShareCard {
      id: smartshareCard
      width: root.cardWidth
      collapseProgress: root.collapseProgress
      outputName: root.screen ? root.screen.name : ""
      onPanelOpening: {
        root.dismissPanels();
        root.popup = "";
        Notifications.State.closePanel();
      }
    }

"""
    inst_anchor = "    Installs.SidebarCard {"
    if source.count(inst_anchor) != 1:
        raise ValueError("Sidebar.qml missing Installs.SidebarCard anchor")
    source = source.replace(inst_anchor, card_qml + inst_anchor)
    return source


def integrate_shell(source: str) -> str:
    if "SmartSharePanelWindow" in source:
        return source

    win_anchor = "      Battery.Notification { bar: sidebar; above: toast }"
    win_replace = (
        win_anchor
        + "\n      SmartSharePanelWindow { bar: sidebar }"
        + "\n      SmartShareCallWindow { bar: sidebar }"
    )
    if source.count(win_anchor) != 1:
        raise ValueError("shell.qml missing Battery.Notification anchor")
    source = source.replace(win_anchor, win_replace)

    ipc_anchor = '  IpcHandler {\n    target: "sidebar"'
    ipc_replace = """  IpcHandler {
    target: "smartshare"
    function toggleApps() {
      const s = Displays.sidebars.length ? Displays.sidebars[0] : "";
      SmartShareState.togglePanel("apps", s);
    }
    function toggleInfo() {
      const s = Displays.sidebars.length ? Displays.sidebars[0] : "";
      SmartShareState.togglePanel("info", s);
    }
    function toggleSwitcher() {
      const s = Displays.sidebars.length ? Displays.sidebars[0] : "";
      SmartShareState.togglePanel("switcher", s);
    }
    function close() { SmartShareState.closePanel(); }
    function refresh() { SmartShareState.refresh(); }
    function previewCall(name: string, state: string) { SmartShareState.setPreviewCall(name, state); }
  }

""" + ipc_anchor
    if source.count(ipc_anchor) != 1:
        raise ValueError("shell.qml missing sidebar IpcHandler anchor")
    source = source.replace(ipc_anchor, ipc_replace)
    return source


def integrate_niri_msg(source: str) -> str:
    if 'title: w.title || ""' in source:
        return source
    old_win = '      isFloating: w.is_floating, layout: w.layout, appId: w.app_id || ""'
    new_win = '      isFloating: w.is_floating, layout: w.layout, appId: w.app_id || "", title: w.title || ""'
    if source.count(old_win) != 1:
        raise ValueError("NiriMsg.qml missing window appId anchor")
    source = source.replace(old_win, new_win)

    old_rec = """        windowRecords.push({
          winId: w.id,
          iconName: info.iconName,"""
    new_rec = """        windowRecords.push({
          winId: w.id,
          appId: w.appId || "",
          title: w.title || "",
          iconName: info.iconName,"""
    if source.count(old_rec) != 1:
        raise ValueError("NiriMsg.qml missing windowRecords anchor")
    source = source.replace(old_rec, new_rec)
    return source


def integrate_window_icon(source: str) -> str:
    if "remoteIconSource" in source:
        return source
    old_prop = "  readonly property bool hovered: pointer.containsMouse"
    new_prop = """  readonly property bool hovered: pointer.containsMouse
  readonly property string remotePkg: {
    const aid = String(root.windowData.appId || "").toLowerCase();
    if (aid !== "scrcpy") return "";
    const title = String(root.windowData.title || "");
    const m = title.match(/^SmartShare\\s*[—-]\\s*([A-Za-z0-9._]+)/);
    return m ? m[1] : "";
  }
  readonly property string remoteIconSource: (root.windowData.dotState || "") === "" && remotePkg !== ""
      ? Shell.SmartShareState.iconSourceFor(remotePkg) : \"\""""
    if source.count(old_prop) != 1:
        raise ValueError("WindowIcon.qml missing hovered anchor")
    source = source.replace(old_prop, new_prop)

    old_img = """  IconImage {
    anchors.centerIn: parent
    visible: (root.windowData.iconSource || "") !== ""
    width: Shell.Theme.workspaceIconSize * (root.lifted ? Shell.Theme.workspaceDragGlyphScale : 1)
    height: width
    source: root.windowData.iconSource || ""
    asynchronous: true
    smooth: true
    opacity: Shell.Theme.translucent || root.hovered || root.lifted ? 1.0 : 0.9

    Behavior on opacity { Shell.HoverAnimation {} }
  }"""
    new_img = """  IconImage {
    anchors.centerIn: parent
    visible: root.remoteIconSource === "" && (root.windowData.iconSource || "") !== ""
    width: Shell.Theme.workspaceIconSize * (root.lifted ? Shell.Theme.workspaceDragGlyphScale : 1)
    height: width
    source: root.windowData.iconSource || ""
    asynchronous: true
    smooth: true
    opacity: Shell.Theme.translucent || root.hovered || root.lifted ? 1.0 : 0.9

    Behavior on opacity { Shell.HoverAnimation {} }
  }

  ClippingRectangle {
    anchors.centerIn: parent
    visible: root.remoteIconSource !== ""
    width: Math.round(22 * (root.controlSize / Shell.Theme.workspaceControlSize)
        * (root.lifted ? Shell.Theme.workspaceDragGlyphScale : 1))
    height: width
    radius: Math.round(width * 0.28)
    color: "transparent"
    opacity: Shell.Theme.translucent || root.hovered || root.lifted ? 1.0 : 0.92
    Behavior on opacity { Shell.HoverAnimation {} }

    Image {
      anchors.fill: parent
      source: root.remoteIconSource
      sourceSize: Qt.size(48, 48)
      fillMode: Image.PreserveAspectCrop
      asynchronous: true
      smooth: true
    }
  }"""
    if source.count(old_img) != 1:
        raise ValueError("WindowIcon.qml missing IconImage anchor")
    source = source.replace(old_img, new_img)
    return source


def prepare():
    base = resolve_base_dir()
    sidebar_src = (base / "Sidebar.qml").read_text(encoding="utf-8")
    shell_src = (base / "shell.qml").read_text(encoding="utf-8")
    niri_msg_src = (base / "NiriMsg.qml").read_text(encoding="utf-8")
    win_icon_src = (base / "minimap" / "WindowIcon.qml").read_text(encoding="utf-8")
    sidebar = integrate_sidebar(sidebar_src)
    shell = integrate_shell(shell_src)
    niri_msg = integrate_niri_msg(niri_msg_src)
    win_icon = integrate_window_icon(win_icon_src)

    RUNTIME.mkdir(mode=0o700, parents=True, exist_ok=True)
    build = Path(tempfile.mkdtemp(prefix="shell-", dir=RUNTIME))
    try:
        for entry in base.iterdir():
            if entry.name in ("Sidebar.qml", "shell.qml", "NiriMsg.qml", "minimap", "smartshare"):
                continue
            target = entry.resolve() if entry.is_symlink() else entry
            (build / entry.name).symlink_to(target)

        # Build minimap dir overlay so WindowIcon.qml can resolve real Android app icons
        minimap_src = (base / "minimap").resolve()
        minimap_out = build / "minimap"
        minimap_out.mkdir(parents=True, exist_ok=True)
        for m_entry in minimap_src.iterdir():
            if m_entry.name == "WindowIcon.qml":
                continue
            (minimap_out / m_entry.name).symlink_to(m_entry.resolve())
        (minimap_out / "WindowIcon.qml").write_text(win_icon, encoding="utf-8")

        for name in (
            "SmartShareState.qml",
            "SmartShareCard.qml",
            "SmartSharePanelWindow.qml",
            "SmartShareCallWindow.qml",
        ):
            src = HERE / name
            if not src.is_file():
                raise ValueError(f"Missing {src}")
            (build / name).symlink_to(src)

        (build / "smartshare").symlink_to(HERE)
        (build / "Sidebar.qml").write_text(sidebar, encoding="utf-8")
        (build / "shell.qml").write_text(shell, encoding="utf-8")
        (build / "NiriMsg.qml").write_text(niri_msg, encoding="utf-8")

        if TARGET.is_symlink() or TARGET.exists():
            if TARGET.is_symlink():
                old = TARGET.readlink()
                TARGET.unlink()
            else:
                raise ValueError(f"Leaving non-symlink config untouched: {TARGET}")
        else:
            old = None
        TARGET.parent.mkdir(parents=True, exist_ok=True)
        TARGET.symlink_to(build)

        # Clean up previous smartshare-shell builds safely
        for child in RUNTIME.iterdir():
            if child != build and child.is_dir() and child.name.startswith("shell-"):
                shutil.rmtree(child, ignore_errors=True)
    except Exception:
        shutil.rmtree(build, ignore_errors=True)
        raise


if __name__ == "__main__":
    try:
        prepare()
    except (OSError, ValueError) as error:
        print(f"SmartShare shell overlay disabled: {error}", file=sys.stderr)
        sys.exit(1)
