#!/bin/bash
# Records tmux control-mode transcripts into ../tests/fixtures.
# Each scenario drives `tmux -C` with a scripted stdin on an isolated server
# (-L socket, -f /dev/null) and saves stdout verbatim after a `# tmux -V` header.
# Usage: scripts/record.sh   (needs tmux on PATH)
set -u
here="$(cd "$(dirname "$0")" && pwd)"
out="$here/../tests/fixtures"
mkdir -p "$out"
sock="xorp-rec-$$"
ver="$(tmux -V)"
SHELLCMD="env -i PS1='\$ ' HOME=$HOME LANG=en_US.UTF-8 TERM=xterm-256color /bin/sh"

# record NAME  -- reads scripted commands from stdin; "sleep N" pauses; "setshell" sets default-command.
record() {
  local name="$1" file="$out/$1.txt" raw
  raw="$(mktemp)"
  tmux -L "$sock" kill-server 2>/dev/null
  (
    while IFS= read -r line; do
      case "$line" in
        "sleep "*) sleep "${line#sleep }" ;;
        setshell) printf 'set -g default-command "%s"\n' "$SHELLCMD" ;;
        *) printf '%s\n' "$line" ;;
      esac
    done
  ) | tmux -u -L "$sock" -f /dev/null -C new-session -s xorp "$SHELLCMD" >"$raw" 2>/dev/null
  { printf '# %s\n' "$ver"; cat "$raw"; } >"$file"
  rm -f "$raw"
  tmux -L "$sock" kill-server 2>/dev/null
}

record attach <<'S'
sleep 0.5
list-windows
sleep 0.3
S

record output <<'S'
sleep 0.5
send-keys -t %0 "printf 'a\\tb\\\\c\\001\\n'" Enter
sleep 0.3
send-keys -t %0 "printf '界\\n'" Enter
sleep 0.5
S

record split <<'S'
sleep 0.5
setshell
split-window -h
sleep 0.4
split-window -v
sleep 0.4
S

record window <<'S'
sleep 0.5
setshell
new-window
sleep 0.4
rename-window "my  shell"
sleep 0.3
kill-window
sleep 0.4
S

record error <<'S'
sleep 0.4
no-such-command
sleep 0.3
S

record exit <<'S'
sleep 0.4
kill-server
sleep 0.4
S
tmux -L "$sock" kill-server 2>/dev/null
exit 0
