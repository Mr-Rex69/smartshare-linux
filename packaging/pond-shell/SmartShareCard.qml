pragma ComponentBehavior: Bound
import QtQuick
import Quickshell
import Quickshell.Widgets

Card {
  id: root

  property real collapseProgress: 0
  property string outputName: ""
  readonly property bool compact: collapseProgress > 0.32
  readonly property bool shown: SmartShareState.hasDevices
  readonly property string mode: SmartShareState.activeTransportMode
  readonly property color dotColor: SmartShareState.statusColor(mode)
  readonly property var latest: SmartShareState.latestApp
  readonly property string latestIcon: latest ? SmartShareState.iconSourceFor(latest.package_name) : ""
  readonly property string latestLetter: latest
      ? ((latest.label || latest.package_name || "?").slice(0, 1).toUpperCase()) : ""

  signal panelOpening

  visible: shown
  radius: compact ? Theme.sidebarCardRadius : 12
  implicitHeight: shown ? 48 : 0
  onYChanged: blurRegion.changed()
  onHeightChanged: blurRegion.changed()

  function updateTooltip(text) {
    if (text === "") {
      SmartShareState.tooltipText = "";
      return;
    }
    const pos = root.mapToItem(null, 0, 0);
    SmartShareState.tooltipAnchorY = pos.y + root.height / 2;
    SmartShareState.tooltipText = text;
  }

  function toggleWithDismiss(mode) {
    const wasOpen = (SmartShareState.panelMode === mode
        && SmartShareState.panelOutputName === root.outputName);
    root.panelOpening();
    if (!wasOpen)
      SmartShareState.togglePanel(mode, root.outputName);
  }

  // Body tap -> Info popup (same size as app grid: phone name, battery ring, media controls)
  MouseArea {
    id: bodyHit
    anchors.fill: parent
    hoverEnabled: true
    cursorShape: Qt.PointingHandCursor
    acceptedButtons: Qt.LeftButton | Qt.RightButton
    onClicked: mouse => {
      if (mouse.button === Qt.RightButton)
        root.toggleWithDismiss("apps");
      else
        root.toggleWithDismiss("info");
    }
  }

  // Icon 1 (Left): Phone icon with live transport dot
  // Hover shows device name; Tap switches phones if multiple, otherwise opens info popup.
  Item {
    id: phoneBtn
    x: root.compact ? Math.round((root.width - width) / 2) : 8
    y: 8
    width: 32
    height: 32
    z: 2

    Rectangle {
      anchors.fill: parent
      radius: 9
      color: phoneHit.containsMouse || (SmartShareState.panelMode === "switcher" && SmartShareState.panelOutputName === root.outputName)
          ? Theme.colors.sidebarButtonHover : "transparent"
      Behavior on color { ColorAnimation { duration: 120; easing.type: Easing.OutCubic } }
    }

    Image {
      anchors.centerIn: parent
      width: 19
      height: 19
      source: Qt.resolvedUrl("smartshare/assets/phone.svg")
      sourceSize: Qt.size(38, 38)
      smooth: true
      opacity: root.mode === "offline" ? 0.45 : (root.mode === "idle" ? 0.8 : 1.0)
    }

    // Status indicator dot
    Rectangle {
      x: 20
      y: 20
      width: 8
      height: 8
      radius: 4
      color: root.dotColor
      border.width: 1.5
      border.color: "#111618"
    }

    MouseArea {
      id: phoneHit
      anchors.fill: parent
      hoverEnabled: true
      cursorShape: Qt.PointingHandCursor
      onEntered: {
        SmartShareState.phoneHovered = true;
        const label = SmartShareState.activeDeviceName
            + " · " + SmartShareState.transportLabel(root.mode);
        root.updateTooltip(label);
      }
      onExited: {
        SmartShareState.phoneHovered = false;
        if (SmartShareState.tooltipText.startsWith(SmartShareState.activeDeviceName))
          root.updateTooltip("");
      }
      onClicked: {
        if (SmartShareState.devices.length > 1)
          root.toggleWithDismiss("switcher");
        else
          root.toggleWithDismiss("info");
      }
    }
  }

  // Right-side pair: Icon 2 (Most recent phone app) + Icon 3 (3x3 dot grid)
  Row {
    visible: !root.compact
    anchors.right: parent.right
    anchors.rightMargin: 8
    anchors.verticalCenter: parent.verticalCenter
    spacing: 4
    z: 2

    // Icon 2: Most recent app used on the phone
    Item {
      id: recentBtn
      width: 32
      height: 32

      Rectangle {
        anchors.fill: parent
        radius: 9
        color: recentHit.containsMouse ? Theme.colors.sidebarButtonHover : "transparent"
        Behavior on color { ColorAnimation { duration: 120; easing.type: Easing.OutCubic } }
      }

      ClippingRectangle {
        anchors.centerIn: parent
        width: 22
        height: 22
        radius: 6
        color: root.latest && root.latestIcon === ""
            ? SmartShareState.accentColorFor(root.latest.package_name)
            : Qt.rgba(1, 1, 1, 0.08)

        Image {
          anchors.fill: parent
          visible: root.latestIcon !== ""
          source: root.latestIcon
          sourceSize: Qt.size(44, 44)
          fillMode: Image.PreserveAspectCrop
          asynchronous: true
          smooth: true
        }

        Text {
          anchors.centerIn: parent
          visible: root.latest !== null && root.latestIcon === ""
          text: root.latestLetter
          color: "#FFFFFF"
          font.family: Theme.fontFamily
          font.pixelSize: 11
          font.weight: Font.Bold
        }

        // Subtle fallback when Shizuku hasn't reported recents yet
        Rectangle {
          anchors.centerIn: parent
          visible: root.latest === null
          width: 8
          height: 8
          radius: 2.5
          color: "transparent"
          border.width: 1.4
          border.color: Qt.rgba(1, 1, 1, 0.42)
        }
      }

      MouseArea {
        id: recentHit
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onEntered: {
          if (root.latest) {
            root.updateTooltip(root.latest.label || root.latest.package_name);
          } else {
            root.updateTooltip("No recent app yet");
          }
        }
        onExited: root.updateTooltip("")
        onClicked: {
          if (root.latest) {
            SmartShareState.focusRecent(root.latest);
          } else {
            root.toggleWithDismiss("apps");
          }
        }
      }
    }

    // Icon 3: 3x3 small dot grid icon -> opens Desktop/Mirror pill + scrollable 3-col app grid
    Item {
      id: gridBtn
      width: 30
      height: 32

      Rectangle {
        anchors.fill: parent
        radius: 9
        color: gridHit.containsMouse || (SmartShareState.panelMode === "apps" && SmartShareState.panelOutputName === root.outputName)
            ? Theme.colors.sidebarButtonHover : "transparent"
        Behavior on color { ColorAnimation { duration: 120; easing.type: Easing.OutCubic } }
      }

      Grid {
        anchors.centerIn: parent
        columns: 3
        rowSpacing: 3
        columnSpacing: 3
        Repeater {
          model: 9
          Rectangle {
            width: 3
            height: 3
            radius: 1.5
            color: (SmartShareState.panelMode === "apps" && SmartShareState.panelOutputName === root.outputName)
                ? Theme.colors.accent : Theme.sidebarForeground
            opacity: gridHit.containsMouse ? 1.0 : 0.82
          }
        }
      }

      MouseArea {
        id: gridHit
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onEntered: root.updateTooltip("Phone apps")
        onExited: root.updateTooltip("")
        onClicked: {
          root.toggleWithDismiss("apps");
        }
      }
    }
  }
}
