---
name: "Audio & Video Media Production"
description: "When producing, editing, transcoding, or rendering audio (.mp3/.wav) or video (.mp4/.webm) with ffmpeg, Python, or JS/Node renderers — read this skill first."
enabled: true
scope: "global"
tags: ["video", "audio", "ffmpeg", "mp4", "mp3", "media"]
---

# Audio & Video Media Production

## Workflow

1. **Inspect runtimes & cache paths**:
   - Call `workspace.env_info` first to see `ffmpeg`, `ffprobe`, `node`, `pnpm`, `python3`, `uv`, `chromium`, `NODE_PATH`, and shared cache env vars.
   - Install transient rendering dependencies inside `/tmp` (not inside the workspace root deliverables folder) so disk quota stays reserved for output media.
2. **Long-running renders**:
   - Use `workspace.run` with `bg: true` for renders/encodes exceeding ~20 seconds, then poll cleanly via `workspace.bg_status` (avoid tight loops; let background progress finish before finalizing).
3. **Media encoding & verification**:
   - Encode deliverable videos cleanly as MP4 (`-c:v libx264 -pix_fmt yuv420p -movflags +faststart`, AAC audio if present) and audio as MP3/AAC/WAV with non-zero duration.
   - Always inspect the finished file with `ffprobe` (duration, resolution, codec, non-zero byte size) before sending!
4. **Deliver cleanly**:
   - Save the final deliverable inside the workspace (`deliverables/<name>.mp4` or `.mp3`), and send it using `chat.send_media` (`path` + concise `caption` + `presentation: "dedicated"` for finished videos/tracks).
