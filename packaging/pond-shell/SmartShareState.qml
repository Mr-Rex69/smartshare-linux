pragma Singleton
pragma ComponentBehavior: Bound
import QtQuick
import Quickshell
import Quickshell.Io

Singleton {
  id: root

  property bool daemonRunning: false
  property var devices: []
  property string selectedDeviceId: ""
  property var transports: ({})
  property var battery: ({})
  property var recentApps: []
  property var apps: []
  property var iconPaths: ({})
  property var callState: null
  property bool callRouteLaptop: false
  property var btAudio: ({})
  property string callFeedback: ""
  property string callActionPending: ""
  property bool callMuted: false
  property var previewCall: null

  // UI coordination state across sidebar & popout windows
  property string panelMode: "" // "", "apps", "info", "switcher"
  property string panelOutputName: ""
  property string tooltipText: ""
  property real tooltipAnchorY: 0
  property real tooltipOffsetX: 0
  property bool phoneHovered: false

  readonly property bool hasDevices: daemonRunning && devices.length > 0
  readonly property var activeDevice: {
    if (!devices.length) return null;
    for (let i = 0; i < devices.length; i++) {
      if (devices[i].device_id === selectedDeviceId) return devices[i];
    }
    return devices[0];
  }
  readonly property string activeDeviceId: activeDevice ? (activeDevice.device_id || "") : ""
  readonly property string activeDeviceName: activeDevice ? (activeDevice.name || activeDeviceId) : ""
  readonly property var activeTransportObj: transports[activeDeviceId] || null
  readonly property string activeTransportMode: activeTransportObj && activeTransportObj.mode
      ? activeTransportObj.mode
      : (activeDevice && activeDevice.last_addr ? "idle" : "offline")
  readonly property var activeBatteryObj: battery[activeDeviceId] || null
  readonly property int batteryLevel: activeBatteryObj && typeof activeBatteryObj.level === "number"
      ? Math.max(0, Math.min(100, Math.round(activeBatteryObj.level))) : -1
  readonly property bool batteryStale: Boolean(activeBatteryObj && activeBatteryObj.stale)
  readonly property bool batteryCharging: Boolean(activeBatteryObj && activeBatteryObj.charging && !batteryStale)
  readonly property var latestApp: recentApps.length > 0 ? recentApps[0] : null
  readonly property var effectiveCall: callState || previewCall
  readonly property string callDeviceId: effectiveCall && effectiveCall.device_id
      ? effectiveCall.device_id : activeDeviceId
  readonly property var activeBtAudio: btAudio[callDeviceId] || null

  readonly property var badgePalette: [
    "#2563EB", "#0891B2", "#059669", "#7C3AED",
    "#DB2777", "#D97706", "#0D9488", "#4F46E5"
  ]

  function statusColor(mode) {
    if (mode === "usb") return "#10B981";
    if (mode === "wifi") return "#3B82F6";
    if (mode === "idle") return "#F59E0B";
    return "#94A3B8";
  }

  function transportLabel(mode) {
    if (mode === "usb") return "USB";
    if (mode === "wifi") return "Wi-Fi";
    if (mode === "idle") return "Standby";
    return "Offline";
  }

  function iconSourceFor(pkg) {
    if (!pkg) return "";
    const p = iconPaths[pkg];
    if (!p) return "";
    return "file://" + p;
  }

  function accentColorFor(pkg) {
    const s = pkg || "?";
    let h = 0;
    for (let i = 0; i < s.length; i++) h = ((h * 31) + s.charCodeAt(i)) | 0;
    return badgePalette[Math.abs(h) % badgePalette.length];
  }

  function send(obj) {
    if (!bridge.running) return;
    bridge.write(JSON.stringify(obj) + "\n");
  }

  function receive(msg) {
    const prevCallState = callState ? (callState.state || "") : "";
    daemonRunning = Boolean(msg.daemon_running);
    devices = Array.isArray(msg.devices) ? msg.devices : [];
    selectedDeviceId = msg.selected_device_id || "";
    transports = msg.transports || ({});
    battery = msg.battery || ({});
    recentApps = Array.isArray(msg.recent_apps) ? msg.recent_apps : [];
    apps = Array.isArray(msg.apps) ? msg.apps : [];
    iconPaths = msg.icon_paths || ({});
    callState = msg.call_state || null;
    callRouteLaptop = Boolean(msg.call_route_laptop);
    btAudio = msg.bt_audio || ({});
    callFeedback = msg.call_feedback || "";
    const nextCallState = callState ? (callState.state || "") : "";
    if (nextCallState !== prevCallState) {
      callActionPending = "";
      if (nextCallState === "" || nextCallState === "ringing") {
        callMuted = false;
      }
    }
  }

  function togglePanel(mode, outputName) {
    if (panelMode === mode && panelOutputName === outputName) {
      closePanel();
      return;
    }
    tooltipText = "";
    panelOutputName = outputName || "";
    panelMode = mode;
    if (mode === "apps" || mode === "info") {
      send({ cmd: mode === "apps" && apps.length === 0 ? "refresh_apps" : "refresh" });
    }
  }

  function closePanel() {
    panelMode = "";
    tooltipText = "";
  }

  function selectDevice(deviceId) {
    send({ cmd: "select_device", device_id: deviceId });
    closePanel();
  }

  function launchApp(pkg) {
    if (!pkg) return;
    send({ cmd: "launch_app", package_name: pkg });
    closePanel();
  }

  function focusRecent(entry) {
    if (!entry || !entry.package_name) return;
    send({
      cmd: "focus_recent",
      package_name: entry.package_name,
      display_id: entry.display_id || 0
    });
    closePanel();
  }

  function launchMirror() {
    send({ cmd: "mirror" });
    closePanel();
  }

  function launchDesktop() {
    send({ cmd: "desktop" });
    closePanel();
  }

  function mediaControl(action) {
    send({ cmd: "media", action: action });
  }

  function callAction(action) {
    if (previewCall && !callState) {
      if (action === "answer") {
        previewCall = Object.assign({}, previewCall, { state: "active" });
      } else if (action === "mute") {
        callMuted = !callMuted;
      } else {
        callMuted = false;
        previewCall = null;
      }
      return;
    }
    if (action === "mute") {
      callMuted = !callMuted;
    } else if (action === "answer") {
      callActionPending = "Answering…";
    } else if (action === "decline") {
      callActionPending = "Declining…";
    } else if (action === "end") {
      callActionPending = "Ending…";
    }
    send({ cmd: "call_action", action: action });
    callPendingReset.restart();
  }

  function setCallRouteLaptop(enabled) {
    callRouteLaptop = Boolean(enabled);
    send({ cmd: "set_call_route_laptop", enabled: callRouteLaptop });
  }

  function connectBtAudio() {
    if (!activeBtAudio || !activeBtAudio.paired) {
      send({ cmd: "open_bt" });
      return;
    }
    send({ cmd: "connect_bt", device_id: callDeviceId });
  }

  Timer {
    id: callPendingReset
    interval: 4000
    repeat: false
    onTriggered: root.callActionPending = ""
  }

  function refreshApps() {
    send({ cmd: "refresh_apps" });
  }

  function refresh() {
    send({ cmd: "refresh" });
  }

  function openGtk(tab) {
    send({ cmd: "open_gtk", tab: tab || "devices" });
    closePanel();
  }

  function setPreviewCall(name, state) {
    if (!name) {
      previewCall = null;
      return;
    }
    previewCall = {
      caller_name: name,
      caller_number: "",
      state: state || "ringing",
      device_name: activeDeviceName || "Phone"
    };
  }

  Timer {
    id: restartTimer
    interval: 3000
    repeat: false
    onTriggered: bridge.running = true
  }

  Process {
    id: bridge
    command: ["python3", Quickshell.shellDir + "/smartshare/smartshare-shell-bridge.py"]
    running: true
    stdinEnabled: true
    stdout: SplitParser {
      onRead: line => {
        try { root.receive(JSON.parse(line)); }
        catch (error) { console.warn("SmartShare bridge parse error:", error); }
      }
    }
    onExited: (exitCode, exitStatus) => {
      root.daemonRunning = false;
      restartTimer.restart();
    }
  }
}
