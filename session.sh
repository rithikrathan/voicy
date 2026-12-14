#!/bin/bash

SESSION="voicy"
TARGET_DIR="$(pwd)"
CLIENT_DIR="/mnt/sda4/projects/voicyClient"


tmux kill-session -t "$SESSION" 2>/dev/null
# editor window
tmux new-session -d -s "$SESSION" -n "editor" -c "$TARGET_DIR"
tmux send-keys -t "$SESSION:editor" "nvim" C-m

# voicy client dir
tmux new-window -t "$SESSION" -n "client" -c "$CLIENT_DIR"
tmux send-keys -t "$SESSION:client" "cd /mnt/sda4/projects/voicyClient" C-m

# agent window 
tmux new-window -t "$SESSION" -n "agent" -c "$TARGET_DIR"
tmux send-keys -t "$SESSION:agent" " voicy target here 0 && sleep 2 && opencode --session ses_d8cadc386ffeT2P4Wpf8z11U83" C-m

# # agent window (using big models for good planning)
tmux new-window -t "$SESSION" -n "agy" -c "$TARGET_DIR"
tmux send-keys -t "$SESSION:agy" " voicy target here && sleep 2 && agy --dangerously-skip-permissions --conversation 768708f5-e8f9-4cfd-9763-920024f73248" C-m

# lazygit window
tmux new-window -t "$SESSION" -n "lazygit" -c "$TARGET_DIR"
tmux send-keys -t "$SESSION:lazygit" "lazygit" C-m

# stats window
tmux new-window -t "$SESSION" -n "voicy" -c "$TARGET_DIR"
tmux send-keys -t "$SESSION:voicy" "watch voicy status" C-m

# shell window
tmux new-window -t "$SESSION" -n "shell" -c "$TARGET_DIR"

tmux select-window -t "$SESSION:editor"
tmux attach-session -t "$SESSION"
