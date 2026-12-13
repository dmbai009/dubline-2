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

## Audio

Clips for the audio engine tests (`src/tests/audio.rs`), every one made of sine tones that
start 0.2 s in, so where a decoder puts its first sample shows:

- stereo: 440 Hz on the left, 660 Hz on the right, 1.5 s;
- 5.1: a tone of its own in every channel, front left 410 Hz, front right 610, centre 830,
  LFE 70, surround left 1030, surround right 1270, so every channel's place in the stereo
  mix can be checked;
- lossless codecs play quieter, shorter tones to keep the files small.

| File | Container | Sound | Notes |
| --- | --- | --- | --- |
| `aac.mp4` | MP4 | AAC-LC stereo | edit list leaves out the encoder's priming; H.264 video with B-frames |
| `aac_delayed.mov` | QuickTime | AAC-LC stereo | starts 0.1 s after the video (empty edit); language `eng` |
| `aac_fragmented.mp4` | fragmented MP4 | AAC-LC stereo | no edit list: the first frame lasts until the video starts |
| `aac.ts` | MPEG transport stream | AAC-LC (ADTS) stereo | several frames in a packet |
| `aac_51.mkv` | Matroska | AAC-LC 5.1 | codec delay |
| `he_aac.m4a` | MP4 | HE-AAC v1 stereo | |
| `he_aac_v2.m4a` | MP4 | HE-AAC v2 (parametric stereo) | |
| `mp3.avi` | AVI | MP3 stereo | H.264 video |
| `mp2.ts` | MPEG transport stream | MP2 stereo | MPEG-2 video |
| `mp2_mono.mkv` | Matroska | MP2 mono | |
| `opus.webm` | WebM | Opus stereo | pre-skip as codec delay, discard padding; VP8 video |
| `opus.mp4` | MP4 | Opus stereo | pre-skip as edit list |
| `opus_51.mkv` | Matroska | Opus 5.1 | |
| `vorbis.webm` | WebM | Vorbis stereo | |
| `flac.mkv` | Matroska | FLAC stereo | |
| `flac_51.mp4` | MP4 | FLAC 5.1, 16 kHz | |
| `alac.mov` | QuickTime | ALAC stereo | |
| `pcm_s24.mov` | QuickTime | PCM 24-bit big-endian, 8 kHz | |
| `pcm.avi` | AVI | PCM 16-bit mono, 11.025 kHz | H.264 video |
| `ac3.avi` | AVI | AC-3 stereo | H.264 video |
| `ac3.ts` | MPEG transport stream | AC-3 stereo | H.264 video |
| `ac3_51.mkv` | Matroska | AC-3 5.1 | language `ukr`, name `Dub` |
| `eac3_51.mp4` | MP4 | E-AC-3 5.1 | |
| `dts_51.mkv` | Matroska | DTS core 5.1 | 0.6 s |
| `truehd_51.mkv` | Matroska | Dolby TrueHD 5.1 | 0.6 s |

`<clip>.pcm`: 2048 frames of FFmpeg's decoding, from 10 ms before the tones start, as 16-bit
little-endian stereo at the clip's own rate. FFmpeg decoded every channel; the frames were
placed on the file's timeline at the times FFmpeg gave them (a jump of more than 0.1 s
filled with silence, except in AVI) and folded down to stereo with the coefficients
Dubline uses (FFmpeg's, scaled so a full-scale signal cannot clip; mono on both sides). The
sample counts the tests expect are FFmpeg's too, except where an edit list ends before the
media (`aac_delayed.mov`, `opus.mp4`): FFmpeg plays the rest, Dubline leaves it out.

The commands:

```sh
f() { ffmpeg -hide_banner -loglevel error -y "$@"; }
G='between(t,0.2,1.3)'; G1='between(t,0.2,0.8)'; G2='between(t,0.2,0.45)'
ST="aevalsrc='0.3*sin(2*PI*440*t)*$G|0.3*sin(2*PI*660*t)*$G':s=48000:d=1.5:c=stereo"
tones() { # amplitude gate duration
  echo "aevalsrc='$1*sin(2*PI*410*t)*$2|$1*sin(2*PI*610*t)*$2|$1*sin(2*PI*830*t)*$2|$1*sin(2*PI*70*t)*$2|$1*sin(2*PI*1030*t)*$2|$1*sin(2*PI*1270*t)*$2':s=48000:d=$3:c=5.1"
}
S51=$(tones 0.25 "$G" 1.5); LL51=$(tones 0.05 "$G1" 1); TH51=$(tones 0.05 "$G2" 0.6); DT51=$(tones 0.25 "$G2" 0.6)
LL="aevalsrc='0.05*sin(2*PI*440*t)*$G1|0.05*sin(2*PI*660*t)*$G1':s=48000:d=1:c=stereo"
V="-f lavfi -i color=c=gray:s=64x64:r=12:d=1.5"
X264="-c:v libx264 -preset ultrafast -x264-params bframes=2:keyint=12 -pix_fmt yuv420p"
f $V -f lavfi -i "$ST" $X264 -c:a aac -b:a 64k aac.mp4
f $V -itsoffset 0.1 -f lavfi -i "$ST" $X264 -c:a aac -b:a 64k -metadata:s:a:0 language=eng aac_delayed.mov
f -f lavfi -i "$S51" -c:a aac -b:a 128k aac_51.mkv
f $V -f lavfi -i "$ST" $X264 -c:a aac -b:a 64k -movflags frag_keyframe+empty_moov+default_base_moof aac_fragmented.mp4
f $V -f lavfi -i "$ST" $X264 -c:a aac -b:a 64k aac.ts
f $V -f lavfi -i "$ST" $X264 -c:a libmp3lame -b:a 64k mp3.avi
f $V -f lavfi -i "$ST" -c:v mpeg2video -c:a mp2 -b:a 128k mp2.ts
f -f lavfi -i "$ST" -ac 1 -c:a mp2 -b:a 96k mp2_mono.mkv
f $V -f lavfi -i "$ST" -c:v libvpx -b:v 50k -c:a libopus -b:a 48k opus.webm
f -f lavfi -i "$ST" -c:a libopus -b:a 48k opus.mp4
f -f lavfi -i "$S51" -c:a libopus -b:a 96k opus_51.mkv
f -f lavfi -i "$ST" -c:a libvorbis -q:a 0 vorbis.webm
f -f lavfi -i "$LL" -sample_fmt s16 -c:a flac flac.mkv
f -f lavfi -i "$LL51" -ar 16000 -sample_fmt s16 -c:a flac flac_51.mp4
f -f lavfi -i "$LL" -sample_fmt s16p -c:a alac alac.mov
f -f lavfi -i "$LL" -ar 8000 -c:a pcm_s24be pcm_s24.mov
f $V -f lavfi -i "$LL" $X264 -ar 11025 -ac 1 -c:a pcm_s16le pcm.avi
f -f lavfi -i "$S51" -c:a ac3 -b:a 192k -metadata:s:a:0 language=ukr -metadata:s:a:0 title=Dub ac3_51.mkv
f $V -f lavfi -i "$ST" $X264 -c:a ac3 -b:a 96k ac3.ts
f $V -f lavfi -i "$ST" $X264 -c:a ac3 -b:a 96k ac3.avi
f -f lavfi -i "$S51" -c:a eac3 -b:a 192k eac3_51.mp4
f -f lavfi -i "$DT51" -af "aformat=channel_layouts=5.1(side)" -c:a dca -b:a 768k -strict -2 dts_51.mkv
f -f lavfi -i "$TH51" -sample_fmt s16p -c:a truehd -strict -2 truehd_51.mkv
```

FFmpeg has no HE-AAC encoder; `he_aac.m4a` and `he_aac_v2.m4a` are the stereo tones (`$ST`)
encoded by `syom` 0.10.3: `syom::encode_with(&[left, right], 48_000, &options)` with
`EncodeOptions::m4a().with_bitrate_bps(48_000).with_he(true)` and
`EncodeOptions::m4a().with_bitrate_bps(32_000).with_he_v2(true)`.
