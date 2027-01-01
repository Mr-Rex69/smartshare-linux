pragma ComponentBehavior: Bound
import QtQuick
import Quickshell
import Quickshell.Wayland
import Quickshell.Widgets

Scope {
  id: scope
  required property var bar

  readonly property string outputName: bar && bar.screen ? bar.screen.name : ""
  readonly property bool active: SmartShareState.panelMode !== ""
      && SmartShareState.panelOutputName === outputName
  readonly property string mode: active ? SmartShareState.panelMode : ""
  readonly property int gridWidth: Theme.sidebarCardExpandedWidth // 156px (info card size)
  readonly property int gridHeight: Theme.workspaceGridMinimumHeight // 160px (info card size)
  readonly property int appsGridWidth: 202 // 4 cols * 46px + 18px margins (~2x area vs 156x160)
  readonly property int appsGridHeight: 248 // 5 rows * 46px + 18px margins (50,096px² vs 24,960px²)
  readonly property int pillHeight: 36
  readonly property int gap: Theme.sidebarCardGap
  readonly property real panelLeft: Theme.sidebarOuterMargin + bar.cardWidth + 10

  // Non-interactive hover tooltip pill (100% click-through)
  PanelWindow {
    id: tooltipWin
    screen: scope.bar.screen
    visible: SmartShareState.tooltipText !== "" && (scope.mode !== "info") && (scope.mode !== "switcher")
        && (!scope.active || scope.mode === "apps")
    color: "transparent"
    anchors { left: true; right: true; top: true; bottom: true }
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.namespace: "pond-smartshare-tooltip-" + (scope.outputName || "unknown")
    WlrLayershell.exclusionMode: ExclusionMode.Ignore
    mask: Region {}

    Rectangle {
      id: tipBox
      x: scope.mode === "apps" ? scope.panelLeft + scope.appsGridWidth + 8 : scope.panelLeft
      y: Math.max(10, Math.min(tooltipWin.height - height - 10,
          (SmartShareState.tooltipAnchorY > 0 ? SmartShareState.tooltipAnchorY : scope.bar.smartshareCardY + 24) - height / 2))
      width: tipLabel.implicitWidth + 18
      height: 26
      radius: 8
      color: PanelStyle.menuSurface
      border.width: 1
      border.color: Qt.alpha(PanelStyle.panelBorder, 0.45)

      Text {
        id: tipLabel
        anchors.centerIn: parent
        text: SmartShareState.tooltipText
        textFormat: Text.PlainText
        color: Theme.sidebarForeground
        font.family: Theme.fontFamily
        font.pixelSize: 12
        font.weight: Font.Medium
      }
    }
  }

  // Interactive popout surface with outside-click dismissal (matches CenterWindow / Battery.Window)
  PanelWindow {
    id: popWin
    property real reveal: scope.active ? 1 : 0
    screen: scope.bar.screen
    visible: scope.active || reveal > 0.001
    color: "transparent"
    BackgroundEffect.blurRegion: Theme.translucent && scope.active && reveal > PanelStyle.blurRevealOpacity
        ? popBlur : null

    Region {
      id: appsPillBlur
      item: scope.mode === "apps" ? desktopPill : null
      radius: desktopPill.radius
    }
    Region {
      id: appsGridBlur
      item: scope.mode === "apps" ? appsCard : null
      radius: appsCard.radius
    }
    Region {
      id: infoBlur
      item: scope.mode === "info" ? infoCard : null
      radius: infoCard.radius
    }
    Region {
      id: switcherBlur
      item: scope.mode === "switcher" ? switcherCard : null
      radius: switcherCard.radius
    }
    Region {
      id: popBlur
      regions: scope.mode === "apps"
          ? [appsPillBlur, appsGridBlur]
          : scope.mode === "info"
          ? [infoBlur]
          : scope.mode === "switcher"
          ? [switcherBlur]
          : []
    }

    function syncBlur() {
      appsPillBlur.changed();
      appsGridBlur.changed();
      infoBlur.changed();
      switcherBlur.changed();
      popBlur.changed();
    }

    Connections {
      target: scope
      function onModeChanged() {
        popWin.syncBlur();
        Qt.callLater(popWin.syncBlur);
      }
    }
    onRevealChanged: Qt.callLater(syncBlur)

    anchors { left: true; right: true; top: true; bottom: true }
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.namespace: "pond-smartshare-panel-" + (scope.outputName || "unknown")
    WlrLayershell.exclusionMode: ExclusionMode.Ignore
    mask: Region {
      intersection: Intersection.Subtract
      regions: [scope.bar.mask]
    }

    Behavior on reveal { Motion { duration: 170 } }

    // Outside click dismisses
    MouseArea {
      anchors.fill: parent
      z: 1
      acceptedButtons: Qt.LeftButton | Qt.RightButton | Qt.MiddleButton
      onClicked: SmartShareState.closePanel()
    }

    // ---------- MODE 1: Apps (Separate Desktop/Mirror Pill + 3-col scrollable Grid) ----------
    Item {
      id: appsGroup
      visible: scope.mode === "apps" || (lastMode === "apps" && popWin.reveal > 0.001)
      property string lastMode: ""
      Connections {
        target: scope
        function onModeChanged() { if (scope.mode !== "") appsGroup.lastMode = scope.mode; }
      }
      z: 3
      x: scope.panelLeft - (1 - popWin.reveal) * 6
      width: scope.appsGridWidth
      height: scope.pillHeight + scope.gap + scope.appsGridHeight
      y: Math.max(Theme.sidebarOuterMargin,
          Math.min(popWin.height - height - Theme.sidebarOuterMargin,
                   scope.bar.smartshareCardY + 24 - height / 2))
      opacity: popWin.reveal

      // Absorb clicks inside the container
      MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.LeftButton | Qt.RightButton
      }

      // Separate Pill above grid: Desktop | Mirror
      Shadow {
        anchors.fill: desktopPill
        cornerRadius: desktopPill.radius
        shadows: PanelStyle.frontShadows
      }
      PanelBackground {
        id: desktopPill
        width: scope.appsGridWidth
        height: scope.pillHeight
        radius: 12

        Row {
          anchors.fill: parent

          // Desktop mode button
          Item {
            width: Math.floor((desktopPill.width - 1) / 2)
            height: desktopPill.height

            Rectangle {
              anchors.fill: parent
              anchors.margins: 3
              radius: 9
              color: deskHit.containsMouse ? PanelStyle.rowHover : "transparent"
            }

            Row {
              anchors.centerIn: parent
              spacing: 5
              Image {
                width: 13
                height: 13
                anchors.verticalCenter: parent.verticalCenter
                source: Qt.resolvedUrl("smartshare/assets/desktop.svg")
                sourceSize: Qt.size(26, 26)
                smooth: true
              }
              Text {
                text: "Desktop"
                color: Theme.sidebarForeground
                font.family: Theme.fontFamily
                font.pixelSize: 11
                font.weight: Font.Medium
              }
            }

            MouseArea {
              id: deskHit
              anchors.fill: parent
              hoverEnabled: true
              cursorShape: Qt.PointingHandCursor
              onClicked: SmartShareState.launchDesktop()
            }
          }

          Rectangle {
            width: 1
            height: 18
            anchors.verticalCenter: parent.verticalCenter
            color: Qt.alpha(Theme.sidebarForeground, 0.16)
          }

          // Mirror full screen button
          Item {
            width: desktopPill.width - 1 - Math.floor((desktopPill.width - 1) / 2)
            height: desktopPill.height

            Rectangle {
              anchors.fill: parent
              anchors.margins: 3
              radius: 9
              color: mirHit.containsMouse ? PanelStyle.rowHover : "transparent"
            }

            Row {
              anchors.centerIn: parent
              spacing: 5
              Image {
                width: 13
                height: 13
                anchors.verticalCenter: parent.verticalCenter
                source: Qt.resolvedUrl("smartshare/assets/mirror.svg")
                sourceSize: Qt.size(26, 26)
                smooth: true
              }
              Text {
                text: "Mirror"
                color: Theme.sidebarForeground
                font.family: Theme.fontFamily
                font.pixelSize: 11
                font.weight: Font.Medium
              }
            }

            MouseArea {
              id: mirHit
              anchors.fill: parent
              hoverEnabled: true
              cursorShape: Qt.PointingHandCursor
              onClicked: SmartShareState.launchMirror()
            }
          }
        }
      }

      // 3-column scrollable app icon grid (default Pond 3x3 app grid size: 156x160)
      Shadow {
        anchors.fill: appsCard
        cornerRadius: appsCard.radius
        shadows: PanelStyle.frontShadows
      }
      PanelBackground {
        id: appsCard
        y: scope.pillHeight + scope.gap
        width: scope.appsGridWidth
        height: scope.appsGridHeight
        radius: 16

        GridView {
          id: appGrid
          anchors.fill: parent
          anchors.leftMargin: 9
          anchors.rightMargin: 9
          anchors.topMargin: 9
          anchors.bottomMargin: 9
          clip: true
          cellWidth: 46
          cellHeight: 46
          boundsBehavior: Flickable.StopAtBounds
          model: SmartShareState.apps
          visible: SmartShareState.apps.length > 0
          ScrollWheel { view: appGrid }

          delegate: Item {
            id: cell
            required property var modelData
            width: appGrid.cellWidth
            height: appGrid.cellHeight
            readonly property string iconSrc: SmartShareState.iconSourceFor(modelData.package_name)
            readonly property string letter: (modelData.label || modelData.package_name || "?").slice(0, 1).toUpperCase()

            Rectangle {
              anchors.centerIn: parent
              width: 40
              height: 40
              radius: 11
              color: cellHit.containsMouse ? PanelStyle.rowHover : "transparent"
              Behavior on color { ColorAnimation { duration: 120; easing.type: Easing.OutCubic } }
            }

            ClippingRectangle {
              anchors.centerIn: parent
              width: 34
              height: 34
              radius: 9
              color: cell.iconSrc === ""
                  ? SmartShareState.accentColorFor(cell.modelData.package_name)
                  : Qt.rgba(1, 1, 1, 0.08)

              Image {
                anchors.fill: parent
                visible: cell.iconSrc !== ""
                source: cell.iconSrc
                sourceSize: Qt.size(68, 68)
                fillMode: Image.PreserveAspectCrop
                asynchronous: true
                smooth: true
              }

              Text {
                anchors.centerIn: parent
                visible: cell.iconSrc === ""
                text: cell.letter
                color: "#FFFFFF"
                font.family: Theme.fontFamily
                font.pixelSize: 15
                font.weight: Font.Bold
              }
            }

            MouseArea {
              id: cellHit
              anchors.fill: parent
              hoverEnabled: true
              cursorShape: Qt.PointingHandCursor
              onEntered: {
                const pos = cell.mapToItem(null, 0, cell.height / 2);
                SmartShareState.tooltipAnchorY = pos.y;
                SmartShareState.tooltipText = cell.modelData.label || cell.modelData.package_name;
              }
              onExited: {
                if (SmartShareState.tooltipText === (cell.modelData.label || cell.modelData.package_name))
                  SmartShareState.tooltipText = "";
              }
              onClicked: SmartShareState.launchApp(cell.modelData.package_name)
            }
          }
        }

        // Thin scrollbar indicator
        Rectangle {
          visible: appGrid.visible && appGrid.contentHeight > appGrid.height
          x: appsCard.width - 5
          width: 2
          radius: 1
          y: 10 + (appsCard.height - 20) * appGrid.visibleArea.yPosition
          height: Math.max(18, (appsCard.height - 20) * appGrid.visibleArea.heightRatio)
          color: Theme.sidebarForeground
          opacity: 0.32
        }

        // Empty state
        Column {
          anchors.centerIn: parent
          spacing: 8
          visible: SmartShareState.apps.length === 0
          Text {
            anchors.horizontalCenter: parent.horizontalCenter
            text: (SmartShareState.activeTransportMode === "offline" || SmartShareState.activeTransportMode === "idle")
                ? "Phone standby" : "No apps loaded"
            color: Theme.sidebarForeground
            opacity: 0.72
            font.family: Theme.fontFamily
            font.pixelSize: 12
          }
          Rectangle {
            anchors.horizontalCenter: parent.horizontalCenter
            width: 72
            height: 26
            radius: 8
            color: reloadHit.containsMouse ? PanelStyle.hover : PanelStyle.controlFill
            Text {
              anchors.centerIn: parent
              text: "Reload"
              color: Theme.sidebarForeground
              font.family: Theme.fontFamily
              font.pixelSize: 11
              font.weight: Font.Medium
            }
            MouseArea {
              id: reloadHit
              anchors.fill: parent
              hoverEnabled: true
              cursorShape: Qt.PointingHandCursor
              onClicked: SmartShareState.refreshApps()
            }
          }
        }
      }
    }

    // ---------- MODE 2: Phone Info (same size as app grid: 156x160) ----------
    Item {
      id: infoGroup
      visible: scope.mode === "info" || (appsGroup.lastMode === "info" && popWin.reveal > 0.001)
      z: 3
      x: scope.panelLeft - (1 - popWin.reveal) * 6
      width: scope.gridWidth
      height: scope.gridHeight
      y: Math.max(Theme.sidebarOuterMargin,
          Math.min(popWin.height - height - Theme.sidebarOuterMargin,
                   scope.bar.smartshareCardY + 24 - height / 2))
      opacity: popWin.reveal

      MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.LeftButton | Qt.RightButton
      }

      Shadow {
        anchors.fill: infoCard
        cornerRadius: infoCard.radius
        shadows: PanelStyle.frontShadows
      }
      PanelBackground {
        id: infoCard
        anchors.fill: parent
        radius: 16

        // Top row: Phone symbol + device name
        Row {
          x: 12
          y: 12
          width: infoCard.width - 24
          spacing: 7
          Image {
            width: 16
            height: 16
            anchors.verticalCenter: parent.verticalCenter
            source: Qt.resolvedUrl("smartshare/assets/phone.svg")
            sourceSize: Qt.size(32, 32)
            smooth: true
          }
          Text {
            width: parent.width - 33
            anchors.verticalCenter: parent.verticalCenter
            text: SmartShareState.activeDeviceName || "Phone"
            textFormat: Text.PlainText
            elide: Text.ElideRight
            color: Theme.sidebarForeground
            font.family: Theme.fontFamily
            font.pixelSize: 12
            font.weight: Font.Medium
          }
          Rectangle {
            width: 7
            height: 7
            radius: 3.5
            anchors.verticalCenter: parent.verticalCenter
            color: SmartShareState.statusColor(SmartShareState.activeTransportMode)
          }
        }

        // Center: Circular battery ring with percentage inside
        Item {
          id: batteryRing
          width: 72
          height: 72
          anchors.horizontalCenter: parent.horizontalCenter
          y: 42
          readonly property int level: SmartShareState.batteryLevel
          readonly property bool charging: SmartShareState.batteryCharging
          readonly property bool stale: SmartShareState.batteryStale
          readonly property color ringColor: {
            if (level < 0) return Qt.rgba(1, 1, 1, 0.25);
            if (stale) return Qt.rgba(1, 1, 1, 0.28);
            if (charging) return "#CBE25B";
            if (level <= 15) return "#EF4444";
            if (level <= 25) return "#F59E0B";
            return "#10B981";
          }

          onLevelChanged: ringCanvas.requestPaint()
          onChargingChanged: ringCanvas.requestPaint()
          onStaleChanged: ringCanvas.requestPaint()
          onVisibleChanged: if (visible) ringCanvas.requestPaint()

          Canvas {
            id: ringCanvas
            anchors.fill: parent
            antialiasing: true
            onPaint: {
              const ctx = getContext("2d");
              ctx.reset();
              const cx = width / 2;
              const cy = height / 2;
              const r = 30;
              const lw = 5.5;

              // Track circle
              ctx.beginPath();
              ctx.arc(cx, cy, r, 0, Math.PI * 2);
              ctx.strokeStyle = "rgba(255, 255, 255, 0.14)";
              ctx.lineWidth = lw;
              ctx.lineCap = "round";
              ctx.stroke();

              // Active arc
              if (batteryRing.level >= 0) {
                const start = -Math.PI / 2;
                const end = start + Math.PI * 2 * (Math.max(2, batteryRing.level) / 100);
                ctx.beginPath();
                ctx.arc(cx, cy, r, start, end);
                ctx.strokeStyle = batteryRing.ringColor.toString();
                ctx.lineWidth = lw;
                ctx.lineCap = "round";
                ctx.stroke();
              }
            }
          }

          Column {
            anchors.centerIn: parent
            spacing: 0
            Image {
              anchors.horizontalCenter: parent.horizontalCenter
              visible: batteryRing.charging
              width: 7
              height: 11
              source: Qt.resolvedUrl("assets/battery/bolt.svg")
              sourceSize: Qt.size(14, 22)
            }
            Text {
              anchors.horizontalCenter: parent.horizontalCenter
              text: batteryRing.level >= 0 ? (batteryRing.level + "%") : "--%"
              color: Theme.sidebarForeground
              opacity: batteryRing.stale ? 0.6 : 1.0
              font.family: Theme.fontFamily
              font.pixelSize: 16
              font.weight: Font.DemiBold
            }
          }
        }

        // Bottom: Media player controls (reusing Pond's native SVGs)
        Row {
          anchors.horizontalCenter: parent.horizontalCenter
          anchors.bottom: parent.bottom
          anchors.bottomMargin: 13
          spacing: 14

          Repeater {
            model: [
              { action: "prev", icon: "assets/media/previous.svg", hover: "assets/media/previous-hover.svg" },
              { action: "play-pause", icon: "assets/media/play.svg", hover: "assets/media/play-hover.svg" },
              { action: "next", icon: "assets/media/next.svg", hover: "assets/media/next-hover.svg" }
            ]
            delegate: Item {
              required property var modelData
              width: 24
              height: 24
              Rectangle {
                anchors.centerIn: parent
                width: 28
                height: 28
                radius: 8
                color: mHit.containsMouse ? PanelStyle.rowHover : "transparent"
              }
              Image {
                anchors.centerIn: parent
                width: 19
                height: 19
                source: Qt.resolvedUrl(mHit.containsMouse ? modelData.hover : modelData.icon)
                sourceSize: Qt.size(38, 38)
                fillMode: Image.PreserveAspectFit
                smooth: true
                opacity: mHit.containsMouse ? 1.0 : 0.85
              }
              MouseArea {
                id: mHit
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: SmartShareState.mediaControl(modelData.action)
              }
            }
          }
        }
      }
    }

    // ---------- MODE 3: Device Switcher ----------
    Item {
      id: switcherGroup
      visible: scope.mode === "switcher" || (appsGroup.lastMode === "switcher" && popWin.reveal > 0.001)
      z: 3
      x: scope.panelLeft - (1 - popWin.reveal) * 6
      width: 184
      height: Math.max(80, 42 + SmartShareState.devices.length * 42)
      y: Math.max(Theme.sidebarOuterMargin,
          Math.min(popWin.height - height - Theme.sidebarOuterMargin,
                   scope.bar.smartshareCardY + 24 - height / 2))
      opacity: popWin.reveal

      MouseArea { anchors.fill: parent }

      Shadow {
        anchors.fill: switcherCard
        cornerRadius: switcherCard.radius
        shadows: PanelStyle.frontShadows
      }
      PanelBackground {
        id: switcherCard
        anchors.fill: parent
        radius: 16

        Text {
          x: 14
          y: 12
          text: "Devices"
          color: Theme.sidebarForeground
          opacity: 0.72
          font.family: Theme.fontFamily
          font.pixelSize: 12
          font.weight: Font.Medium
        }

        Column {
          x: 8
          y: 34
          width: switcherCard.width - 16
          spacing: 2

          Repeater {
            model: SmartShareState.devices
            delegate: Rectangle {
              id: devRow
              required property var modelData
              readonly property bool isActive: modelData.device_id === SmartShareState.activeDeviceId
              readonly property var tr: SmartShareState.transports[modelData.device_id] || null
              readonly property string devMode: tr && tr.mode ? tr.mode : (modelData.last_addr ? "idle" : "offline")
              width: parent.width
              height: 40
              radius: 10
              color: dHit.containsMouse ? PanelStyle.rowHover : (isActive ? Qt.alpha(PanelStyle.accent, 0.10) : "transparent")

              Row {
                anchors.fill: parent
                anchors.leftMargin: 10
                anchors.rightMargin: 10
                spacing: 8

                Rectangle {
                  width: 8
                  height: 8
                  radius: 4
                  anchors.verticalCenter: parent.verticalCenter
                  color: SmartShareState.statusColor(devRow.devMode)
                }

                Column {
                  width: parent.width - 36
                  anchors.verticalCenter: parent.verticalCenter
                  spacing: 1
                  Text {
                    width: parent.width
                    text: devRow.modelData.name || devRow.modelData.device_id
                    elide: Text.ElideRight
                    color: Theme.sidebarForeground
                    font.family: Theme.fontFamily
                    font.pixelSize: 12
                    font.weight: devRow.isActive ? Font.DemiBold : Font.Medium
                  }
                  Text {
                    text: SmartShareState.transportLabel(devRow.devMode)
                    color: Theme.sidebarForeground
                    opacity: 0.55
                    font.family: Theme.fontFamily
                    font.pixelSize: 11
                  }
                }

                Image {
                  visible: devRow.isActive
                  width: 12
                  height: 12
                  anchors.verticalCenter: parent.verticalCenter
                  source: Qt.resolvedUrl("assets/check.svg")
                  sourceSize: Qt.size(24, 24)
                  smooth: true
                }
              }

              MouseArea {
                id: dHit
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: SmartShareState.selectDevice(devRow.modelData.device_id)
              }
            }
          }
        }
      }
    }
  }
}
