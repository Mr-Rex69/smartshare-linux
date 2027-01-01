pragma ComponentBehavior: Bound
import QtQuick
import Quickshell
import Quickshell.Wayland

// Automatic call popout beside the SmartShare sidebar widget (similar height to widget).
PanelWindow {
  id: root
  required property var bar

  readonly property var callObj: SmartShareState.effectiveCall
  readonly property bool ringing: Boolean(callObj && callObj.state === "ringing")
  readonly property string callerName: callObj ? (callObj.caller_name || "Unknown") : ""
  readonly property var btObj: SmartShareState.activeBtAudio
  readonly property bool btConnected: Boolean(btObj && btObj.connected)
  readonly property bool btPaired: Boolean(btObj && btObj.paired)
  readonly property string subtitleText: {
    if (SmartShareState.callFeedback !== "") return SmartShareState.callFeedback;
    if (SmartShareState.callActionPending !== "") return SmartShareState.callActionPending;
    if (!callObj) return "";
    return ringing ? "Incoming call" : (SmartShareState.callMuted ? "Active · Muted" : "Active call");
  }
  readonly property string audioText: {
    if (!SmartShareState.callRouteLaptop)
      return btPaired ? "Phone audio" : "Phone audio · Pair BT";
    if (btConnected) return "PC audio (BT)";
    if (btPaired) return "PC audio · Auto";
    return "Pair BT for PC audio";
  }
  readonly property real panelLeft: Theme.sidebarOuterMargin + bar.cardWidth + 10
  readonly property int cardWidth: 244
  readonly property int cardHeight: 72
  readonly property real panelTop: Math.max(Theme.sidebarOuterMargin,
      Math.min(height - cardHeight - Theme.sidebarOuterMargin, bar.smartshareCardY - 12))
  property real reveal: callObj !== null ? 1 : 0

  screen: bar.screen
  visible: callObj !== null || reveal > 0.001
  color: "transparent"
  BackgroundEffect.blurRegion: Theme.translucent && reveal > PanelStyle.blurRevealOpacity
      ? callCard.blurRegion : null

  anchors { left: true; right: true; top: true; bottom: true }
  WlrLayershell.layer: WlrLayer.Overlay
  WlrLayershell.namespace: "pond-smartshare-call-" + (screen ? screen.name : "unknown")
  WlrLayershell.exclusionMode: ExclusionMode.Ignore

  mask: Region {
    x: callCard.x
    y: callCard.y
    width: callCard.width
    height: callCard.height
  }

  Behavior on reveal { Motion { duration: 180 } }

  Shadow {
    anchors.fill: callCard
    cornerRadius: callCard.radius
    shadows: PanelStyle.frontShadows
    opacity: root.reveal
  }

  PanelBackground {
    id: callCard
    x: root.panelLeft - (1 - root.reveal) * 10
    y: root.panelTop
    width: root.cardWidth
    height: root.cardHeight
    radius: 14
    opacity: root.reveal

    Column {
      anchors.fill: parent
      anchors.leftMargin: 14
      anchors.rightMargin: 10
      anchors.topMargin: 8
      anchors.bottomMargin: 6
      spacing: 4

      // Top row: caller info + Answer/Decline (or Mute/Hang Up)
      Row {
        width: parent.width
        height: 36
        spacing: 8

        Column {
          width: parent.width - 76 - 8
          anchors.verticalCenter: parent.verticalCenter
          spacing: 1

          Text {
            width: parent.width
            text: root.callerName
            textFormat: Text.PlainText
            elide: Text.ElideRight
            color: Theme.sidebarForeground
            font.family: Theme.fontFamily
            font.pixelSize: 13
            font.weight: Font.DemiBold
          }

          Text {
            width: parent.width
            text: root.subtitleText
            elide: Text.ElideRight
            color: SmartShareState.callFeedback !== ""
                ? "#F59E0B"
                : (root.ringing ? "#38BDF8" : "#10B981")
            font.family: Theme.fontFamily
            font.pixelSize: 11
            font.weight: Font.Medium
          }
        }

        // Two circular action buttons: Answer/Decline (ringing) or Mute/Hang Up (active)
        Row {
          anchors.verticalCenter: parent.verticalCenter
          spacing: 8

          // Primary circle: Answer (green phone pickup) or Mute
          Rectangle {
            width: 34
            height: 34
            radius: 17
            color: root.ringing
                ? (primaryHit.containsMouse ? "#059669" : "#10B981")
                : (SmartShareState.callMuted
                    ? (primaryHit.containsMouse ? "#D97706" : "#F59E0B")
                    : (primaryHit.containsMouse ? Qt.rgba(1, 1, 1, 0.24) : Qt.rgba(1, 1, 1, 0.14)))
            Behavior on color { ColorAnimation { duration: 120; easing.type: Easing.OutCubic } }

            Image {
              anchors.centerIn: parent
              width: 17
              height: 17
              source: Qt.resolvedUrl(root.ringing
                  ? "smartshare/assets/call-answer.svg"
                  : "smartshare/assets/mic-muted.svg")
              sourceSize: Qt.size(34, 34)
              smooth: true
            }

            MouseArea {
              id: primaryHit
              anchors.fill: parent
              hoverEnabled: true
              cursorShape: Qt.PointingHandCursor
              onClicked: SmartShareState.callAction(root.ringing ? "answer" : "mute")
            }
          }

          // Secondary circle: Decline / Hang Up (red)
          Rectangle {
            width: 34
            height: 34
            radius: 17
            color: declineHit.containsMouse ? "#DC2626" : "#EF4444"
            Behavior on color { ColorAnimation { duration: 120; easing.type: Easing.OutCubic } }

            Image {
              anchors.centerIn: parent
              width: 18
              height: 18
              source: Qt.resolvedUrl("smartshare/assets/call-decline.svg")
              sourceSize: Qt.size(36, 36)
              smooth: true
            }

            MouseArea {
              id: declineHit
              anchors.fill: parent
              hoverEnabled: true
              cursorShape: Qt.PointingHandCursor
              onClicked: SmartShareState.callAction(root.ringing ? "decline" : "end")
            }
          }
        }
      }

      // Bottom strip: toggle between phone audio (pickup/control only) and laptop output/mic
      Item {
        width: parent.width
        height: 20

        Rectangle {
          anchors.fill: parent
          anchors.leftMargin: -4
          anchors.rightMargin: -4
          radius: 6
          color: btHit.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
        }

        Row {
          anchors.verticalCenter: parent.verticalCenter
          spacing: 6

          Rectangle {
            width: 6
            height: 6
            radius: 3
            anchors.verticalCenter: parent.verticalCenter
            color: !SmartShareState.callRouteLaptop
                ? Qt.rgba(1, 1, 1, 0.45)
                : (root.btConnected ? "#10B981" : "#F59E0B")
          }

          Text {
            text: root.audioText
            color: Theme.sidebarForeground
            opacity: SmartShareState.callRouteLaptop ? 0.9 : 0.72
            font.family: Theme.fontFamily
            font.pixelSize: 10
            font.weight: Font.Medium
          }
        }

        // Compact toggle switch on the right for laptop call audio
        Rectangle {
          anchors.right: parent.right
          anchors.verticalCenter: parent.verticalCenter
          width: 26
          height: 14
          radius: 7
          color: SmartShareState.callRouteLaptop ? "#10B981" : Qt.rgba(1, 1, 1, 0.20)
          Behavior on color { ColorAnimation { duration: 140; easing.type: Easing.OutCubic } }

          Rectangle {
            width: 10
            height: 10
            radius: 5
            y: 2
            x: SmartShareState.callRouteLaptop ? 14 : 2
            color: "#FFFFFF"
            Behavior on x { NumberAnimation { duration: 140; easing.type: Easing.OutCubic } }
          }
        }

        MouseArea {
          id: btHit
          anchors.fill: parent
          hoverEnabled: true
          cursorShape: Qt.PointingHandCursor
          onClicked: {
            if (!SmartShareState.callRouteLaptop && !root.btPaired) {
              SmartShareState.connectBtAudio();
            } else {
              SmartShareState.setCallRouteLaptop(!SmartShareState.callRouteLaptop);
            }
          }
        }
      }
    }
  }
}
