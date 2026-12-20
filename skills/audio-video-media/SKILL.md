---
name: "Audio & Video Media Production"
description: "When producing, editing, transcoding, or rendering audio (.mp3/.wav) or video (.mp4/.webm) with ffmpeg, Python, or JS/Node renderers — read this skill first."
enabled: true
scope: "global"
tags: ["video", "audio", "ffmpeg", "mp4", "mp3", "media"]
---

# Audio & Video Media Production

## Mono workspace mapping

- Inspect `workspace.env_info` first (`ffmpeg`, `ffprobe`, `node`, `pnpm`,
  `python3`, `uv`, shared caches under `/opt/mono-cache`). Install transient
  renderer deps in `/tmp` only (`pnpm`/`uv`) so quota stays for output media.
- Renders/encodes routinely exceed 10s: `workspace.run` auto-promotes them
  to background and returns control immediately. Briefly tell the user via
  `chat.speak` that rendering continues in the background, keep working or
  end cleanly — you will be woken with the finished result. Do not poll
  `workspace.bg_status` in a loop.
- Final media lives in `deliverables/<name>.mp4|.mp3`; deliver with
  `chat.send_media` `presentation: "artifact"` (a finished track/video is a
  durable deliverable). Only tiny inline previews use `"inline"`.

## Encoding standards

- **Video**: MP4 with `-c:v libx264 -pix_fmt yuv420p -movflags +faststart`
  (browser/streaming-safe), AAC audio when a soundtrack exists, resolution
  set explicitly (e.g. 1280×720), even dimensions only.
- **Audio**: MP3 (192k) or AAC for sharing, WAV for editing masters. Normalize
  loudness when assembling from mixed sources (`loudnorm` two-pass or
  `dynaudnorm`); fade in/out instead of hard cuts.
- **Slideshows/renders**: generate frames in `/tmp`, encode at a sane fps,
  add captions/subtitles (`.srt` sidecar or burned-in only when asked) —
  never ship a render whose timing/duration you didn't verify.
- Keep intermediates in `/tmp`; copy only the final master to `deliverables/`.
- **Remotion**: `/tmp` is disk-backed scratch inside your workspace quota
  (cleared on runtime restart); deps (~260 MB) plus Remotion's webpack cache
  (~200 MB) would exhaust it. Always render with `--bundle-cache=false
  --concurrency=1`, write the output to `/tmp` first, then copy the final mp4
  to `deliverables/`. The browser comes from `REMOTION_CHROME_EXECUTABLE`
  (already set); do not add Chromium flags. `workspace.run` workdir must be
  relative to the workspace root; absolute paths are rejected.

## Verify before sending (always)

1. `ffprobe` the output: duration > 0, expected resolution/codecs, non-zero
   byte size, audio stream present when expected.
2. Spot-check frames (`ffmpeg -ss <t> -frames:v 1`) and audio level when the
   render is visual/music — a silent or black render must never be delivered
   as success.
3. Confirm the exact `deliverables/` path exists; then `chat.send_media`.
