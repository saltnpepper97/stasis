import QtQuick
import Quickshell
import Quickshell.Io

Text {
    id: label

    property var status: null
    property double now: Date.now()
    readonly property var nextStep: status && status.next
    textFormat: Text.PlainText
    text: {
        if (!status) return "Stasis not running"
        if (!nextStep) return status.state
        const seconds = Math.max(0, Math.ceil((nextStep.at_ms - now) / 1000))
        return status.state + " · " + nextStep.step + " in " + seconds + "s"
    }

    Timer {
        interval: 1000
        repeat: true
        running: !!label.nextStep && label.now < label.nextStep.at_ms
        onTriggered: label.now = Date.now()
    }

    Socket {
        id: socket
        path: Quickshell.env("XDG_RUNTIME_DIR") + "/stasis/stasis.sock"
        connected: true
        onConnectionStateChanged: {
            if (connected) {
                write('{"cmd":"subscribe"}\n')
                flush()
            } else {
                label.status = null
                retry.restart()
            }
        }
        onError: retry.restart()
        parser: SplitParser {
            splitMarker: "\n"
            onRead: data => {
                const message = JSON.parse(data)
                // The first line only confirms the subscription.
                if (message.v === 1) {
                    label.now = Date.now()
                    label.status = message
                }
            }
        }
    }

    Timer {
        id: retry
        interval: 5000
        onTriggered: if (!socket.connected) socket.connected = true
    }
}
