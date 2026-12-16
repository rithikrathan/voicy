#!/bin/bash

SESSION="ProjectVoicy"
TARGET_DIR="$(pwd)"

tmux kill-session -t "$SESSION" 2>/dev/null

# custom: [voicy] (2 panes, horizontal layout)
tmux new-session -d -s "$SESSION" -n "[voicy]" -c "$TARGET_DIR"
tmux split-window -h -t "$SESSION:[voicy]" -p 50 -c "$TARGET_DIR"
tmux send-keys -t "$SESSION:[voicy].1" "cd /mnt/sda4/projects/voicy" C-m

tmux select-window -t "$SESSION:editor"
tmux attach-session -t "$SESSION"
