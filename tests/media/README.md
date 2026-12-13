# Test media

Synthetic clips for the video engine tests (`src/tests/engine.rs`), the export tests
(`src/tests/export.rs`) and the import tests.
Every clip was generated with FFmpeg from its `testsrc2` pattern (a running time and frame
counter over moving colour bars): 320×180, 24 fps, 2 seconds (48 frames), a keyframe every
12 frames. None of it is copyrighted material.

| File | Container | Video | Notes |
| --- | --- | --- | --- |
| `h264_main.mp4` | MP4 | H.264 Main, 8-bit 4:2:0, 3 B-frames | AAC sound (440 Hz) |
| `h264_high10.mkv` | Matroska | H.264 High 10, 10-bit 4:2:0 | |
| `h264_high422.mkv` | Matroska | H.264 High 4:2:2, 10-bit 4:2:2 | |
| `h264.mov` | QuickTime | H.264 Main, 8-bit 4:2:0 | |
| `h264_fragmented.mp4` | fragmented MP4 | H.264 Main, 8-bit 4:2:0 | empty `moov`, no edit list |
| `h264_ts.ts` | MPEG transport stream | H.264 Main, 8-bit 4:2:0, 3 B-frames | parameter sets in band, as camcorders write |
| `hevc_main.mp4` | MP4 (`hvc1`) | HEVC Main, 8-bit 4:2:0 | |
| `hevc_main10_cra.mkv` | Matroska | HEVC Main 10, 10-bit 4:2:0 | open GOP: CRA keyframes with leading pictures; Opus sound |
| `hevc_pq.mkv` | Matroska | HEVC Main 10, 10-bit 4:2:0 | BT.2020 primaries, PQ transfer, BT.2020 matrix in the VUI |
| `av1_8.webm` | WebM | AV1, 8-bit 4:2:0 | |
| `av1_10.mp4` | MP4 | AV1, 10-bit 4:2:0 | |
| `vp9_8.webm` | WebM | VP9 profile 0, 8-bit | |
| `vp9_10.mkv` | Matroska | VP9 profile 2, 10-bit | |
| `vp8.webm` | WebM | VP8 | |
| `mpeg2.mkv` | Matroska | MPEG-2, 2 B-frames | |
| `mpeg2_ts.ts` | MPEG transport stream | MPEG-2, 2 B-frames | |
| `mpeg4.avi` | AVI | MPEG-4 Part 2 (XviD tag), 2 B-frames | |
| `mjpeg.avi` | AVI | Motion JPEG | 12 frames (0.5 s) |

References, written by FFmpeg from its own decoding:

- `*.sha256`: the SHA-256 of every decoded frame (`-f framehash -hash sha256`), for the
  decoders that match FFmpeg bit for bit.
- `*.thumbs`: every frame scaled to 32×18 with area averaging, raw 4:2:0 (864 bytes a frame),
  for MPEG-2, MPEG-4 Part 2 and Motion JPEG, whose decoders differ from FFmpeg's by rounding.

The commands:

```sh
f() { ffmpeg -hide_banner -loglevel error -y "$@"; }
V="-f lavfi -i testsrc2=size=320x180:rate=24:duration=2"
A="-f lavfi -i sine=frequency=440:sample_rate=48000:duration=2"
X264="-x264-params scenecut=0:keyint=12:min-keyint=12:bframes=3"
f $V $A -c:v libx264 -profile:v main -pix_fmt yuv420p $X264 -crf 30 -c:a aac -b:a 48k h264_main.mp4
f $V -c:v libx264 -profile:v high10 -pix_fmt yuv420p10le $X264 -crf 30 h264_high10.mkv
f $V -c:v libx264 -profile:v high422 -pix_fmt yuv422p10le $X264 -crf 30 h264_high422.mkv
f $V -c:v libx264 -profile:v main -pix_fmt yuv420p $X264 -crf 30 h264.mov
f $V -c:v libx264 -profile:v main -pix_fmt yuv420p $X264 -crf 30 -movflags frag_keyframe+empty_moov+default_base_moof h264_fragmented.mp4
f $V -c:v libx264 -profile:v main -pix_fmt yuv420p $X264 -crf 30 -f mpegts h264_ts.ts
f $V -c:v libx265 -pix_fmt yuv420p -tag:v hvc1 -x265-params log-level=error:keyint=12:min-keyint=12:scenecut=0:bframes=3 -crf 32 hevc_main.mp4
f $V $A -c:v libx265 -pix_fmt yuv420p10le -x265-params log-level=error:keyint=12:min-keyint=12:scenecut=0:open-gop=1:bframes=4 -crf 32 -c:a libopus -b:a 32k hevc_main10_cra.mkv
f $V -c:v libx265 -pix_fmt yuv420p10le -x265-params log-level=error:keyint=12:min-keyint=12:scenecut=0:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc -color_primaries bt2020 -color_trc smpte2084 -colorspace bt2020nc -crf 32 hevc_pq.mkv
f $V -c:v libsvtav1 -pix_fmt yuv420p -g 12 -crf 45 av1_8.webm
f $V -c:v libsvtav1 -pix_fmt yuv420p10le -g 12 -crf 45 av1_10.mp4
f $V -c:v libvpx-vp9 -b:v 300k -g 12 -pix_fmt yuv420p vp9_8.webm
f $V -c:v libvpx-vp9 -b:v 300k -g 12 -profile:v 2 -pix_fmt yuv420p10le vp9_10.mkv
f $V -c:v libvpx -b:v 300k -g 12 vp8.webm
f $V -c:v mpeg2video -q:v 9 -g 12 -bf 2 mpeg2.mkv
f $V -c:v mpeg4 -vtag xvid -q:v 7 -g 12 -bf 2 mpeg4.avi
f $V -c:v mjpeg -q:v 12 -frames:v 12 mjpeg.avi
f $V -c:v mpeg2video -q:v 9 -g 12 -bf 2 -f mpegts mpeg2_ts.ts
for clip in h264_main.mp4 h264_high10.mkv h264_high422.mkv h264.mov h264_fragmented.mp4 hevc_main.mp4 hevc_main10_cra.mkv hevc_pq.mkv av1_8.webm av1_10.mp4 vp9_8.webm vp9_10.mkv vp8.webm; do
  f -i $clip -map 0:v:0 -f framehash -hash sha256 ${clip%.*}.sha256
done
for clip in mpeg2.mkv mpeg4.avi mjpeg.avi mpeg2_ts.ts; do
  f -i $clip -map 0:v:0 -vf scale=32:18:flags=area -f rawvideo ${clip%.*}.thumbs
done
```
