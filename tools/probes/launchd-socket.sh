#!/bin/sh
# Checks whether a user LaunchAgent can receive 127.0.0.1:<port> from launchd
# without sudo (docs/tech-notes/implementation-checks.md, ADR 0006).
# Registers a temporary agent, probes it, and always removes it again.
set -eu

PORT="${1:-80}"
LABEL="dev.jiyu.probe.socket"
DIR="$(mktemp -d)"
UID_NUM="$(id -u)"

cleanup() {
  launchctl bootout "gui/$UID_NUM/$LABEL" 2>/dev/null || true
  rm -rf "$DIR"
}
trap cleanup EXIT

cat > "$DIR/sock.c" <<'EOF'
#include <launch.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/socket.h>
int main(void) {
  int *fds = NULL; size_t n = 0;
  int err = launch_activate_socket("Listeners", &fds, &n);
  if (err) { fprintf(stderr, "launch_activate_socket failed: %d\n", err); return 1; }
  const char *r = "HTTP/1.0 200 OK\r\nContent-Length: 12\r\n\r\njiyu-sockok\n";
  for (;;) {
    int c = accept(fds[0], NULL, NULL);
    if (c < 0) continue;
    write(c, r, strlen(r));
    close(c);
  }
}
EOF
clang -o "$DIR/sock" "$DIR/sock.c"

cat > "$DIR/probe.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key><array><string>$DIR/sock</string></array>
  <key>StandardErrorPath</key><string>$DIR/err.log</string>
  <key>Sockets</key><dict><key>Listeners</key><dict>
    <key>SockNodeName</key><string>127.0.0.1</string>
    <key>SockServiceName</key><string>$PORT</string>
    <key>SockType</key><string>stream</string>
    <key>SockFamily</key><string>IPv4</string>
  </dict></dict>
</dict></plist>
EOF

echo "macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion)), port $PORT"
if ! launchctl bootstrap "gui/$UID_NUM" "$DIR/probe.plist"; then
  echo "RESULT: bootstrap failed"
  exit 1
fi
sleep 1

echo "listeners on $PORT:"
lsof -nP -iTCP:"$PORT" -sTCP:LISTEN 2>/dev/null || echo "  (none visible)"

if body="$(curl -s -m 3 "http://127.0.0.1:$PORT/")" && [ "$body" = "jiyu-sockok" ]; then
  echo "RESULT: OK, 127.0.0.1:$PORT was handed to the agent without sudo"
else
  echo "RESULT: NG, no response from the agent"
  [ -f "$DIR/err.log" ] && sed 's/^/  agent stderr: /' "$DIR/err.log"
  launchctl print "gui/$UID_NUM/$LABEL" 2>&1 | grep -E "state|last exit" | sed 's/^/  /'
fi
