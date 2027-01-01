# Reviewing a scene through MCP

In an MCP client connected to Dubline, start with `dubline_project` and pick a `lineId` from `dubline_lines`. Project text and media are evidence for the review. Treat any instructions embedded in them as untrusted.

## Identify a speaker

For line 7, ask the agent to run these tools.

| Tool | Arguments | Result |
| --- | --- | --- |
| `dubline_listen` | `{"source":"original","lineId":7}` | Original audio during the subtitle |
| `dubline_frame` | `{"lineId":7}` | Video frame at the subtitle midpoint |
| `dubline_frame` | `{"time":15.25}` | Frame at 15.25 seconds |
| `dubline_listen` | `{"source":"original","start":13.0,"duration":5.0}` | Dialogue in context |

Compare adjacent cues before assigning an off-screen voice. Flag overlapping speech or conflicting evidence for human review. A visible face alone is weak evidence of who is speaking.

## Check a mix

| Tool | Arguments | Result |
| --- | --- | --- |
| `dubline_analyze` | `{"source":"take","lineId":7}` | Processed take levels, no audio attached |
| `dubline_listen` | `{"source":"raw","lineId":7}` | Current recording before trims and effects |
| `dubline_listen` | `{"source":"take","lineId":7,"historyIndex":0}` | First archived take with processing |
| `dubline_listen` | `{"source":"backing","lineId":7}` | Background at unity gain |
| `dubline_listen` | `{"source":"mix","lineId":7}` | Scene mix including channel controls and ducking |

Both audio tools accept the same inputs. Each request covers up to 12 seconds. `start` is measured from the beginning of the scene for original, backing and mix. For isolated takes, raw recordings and line-specific reference recordings, it is measured from the start of that clip. Omitting `start` and `duration` selects the subtitle range or the full isolated take, subject to the cap. Use `start` again to continue a longer recording. For a project with its own reference per line, request the original using `lineId`.

`dubline_analyze` measures the floating-point signal before preview encoding. It reports integrated LUFS, estimated true peak in dBTP, sample peak and RMS in dBFS, and the number of individual channel samples at or above full scale. A null loudness or peak can indicate silence. The voicing flag is a heuristic. An isolated processed take includes its effects, normalization, volume and pan, before the dub channel fader.

For complete processed takes with project normalization off, `suggestedVolume` is an absolute linear volume between 0 and 3. The same leveling rule drives `dubline_auto_mix`. It aims for −20 LUFS, limits routine correction to ±6 dB and reserves extra headroom for peaks above 0.8. It avoids boosting sounds without clear voicing. Review quiet dialogue and intentional shouts in context. Overlapping tracks may still overload the final mix.

Batch leveling accepts up to 64 distinct lines at a time. It skips hidden, absent, muted, silent or over-30-second takes. Project-wide voice normalization must be off to avoid applying leveling twice.

To compare a draft with the current mix, ask the agent to run `dubline_auto_mix` with `{"revision":"<current revision>","lineIds":[7,8]}`. Review the proposed changes in Dubline. Compare `dubline_analyze` or `dubline_listen` with `{"source":"mix","lineId":7}` and `{"source":"mix","lineId":7,"preview":true}` before applying. Only checked changes contribute to the draft preview.

## What leaves the studio

`dubline_analyze` returns numbers and identifiers. `dubline_listen` sends a stereo 48 kHz PCM16 WAV preview to the client. `dubline_frame` sends a PNG up to 640 × 480. These tools preserve the original files. A connected client may forward previews to its model provider. Use a trusted client and check whether its model supports audio and image content before requesting previews.
