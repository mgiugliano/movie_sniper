# Movie Sniper

Trim, crop, mute, detach audio and change the speed of videos of any size,
right in your browser. Nothing is uploaded and nothing needs to be installed.

## Open the app

**[▶ Launch Movie Sniper on GitHub Pages](https://blog.giugliano.info/movie_sniper/)**

- Live app: https://blog.giugliano.info/movie_sniper/
- GitHub Pages address: https://mgiugliano.github.io/movie_sniper/ (it
  redirects to the link above, which is this account's custom domain)

The app is served from the `docs/` folder of the `main` branch. It runs
entirely in your browser; your videos are never uploaded. Chrome or Edge on a
desktop is recommended.

## What it does

- Opens MP4, MOV, M4V and M4A files of any size, including files of many
  gigabytes. The file is read in small pieces on demand and is never loaded
  into memory as a whole. A 4.4 GB file opens in about 0.1 s.
- Shows a timeline with keyframe thumbnails and keyframe markers.
- Trims the start and the end with frame accuracy. Use the handles on the
  timeline, the **Set start** and **Set end** buttons, or type the times.
- Crops each frame with a draggable box or exact numbers. Aspect presets are
  Free, Original, 16:9, 9:16, 1:1 and 4:3.
- Audio: keep it, mute it (remove the track), or detach it and save only the
  soundtrack as `.m4a`.
- Changes the speed from 0.25× to 4×. The audio keeps its pitch.
- Makes the output smaller: lower the **resolution** (1080p, 720p, 540p,
  480p, 360p or 240p, measured on the short side; only sizes below the
  current picture are offered) and/or choose a **compression** level (High
  quality, Balanced or Smaller file).
- Adds **text overlays**: any number of annotations, each with its own text
  (multi-line), position, size, color, style (shadow, box or plain) and time
  range. Drag them on the video to place them; they are burned into the
  picture and stay correct with crop, resize and rotated phone videos.
- Shows the **estimated output size in MB** and the change versus the
  source, updated live. It is exact for lossless copies; for re-encoded parts
  it is computed from the encoder's target bitrate (typically within ±20%).
- Lets you choose the output file name and shows full information about the
  loaded file: container, codecs, resolution, rotation, frame rate, keyframes,
  bitrates, color information, audio format and metadata tags.
- Has a dark and a light theme.

## Why it is fast

Most edits need **no re-encoding**. Trimming, muting, detaching the audio and
changing the speed of the video are done by rewriting the MP4 index and
copying the compressed data as is. Copying is about as fast as the disk, and
the quality is identical to the original.

- Cuts are frame accurate even when they do not fall on a keyframe. The cut
  starts at the previous keyframe, and an MP4 edit list hides the extra
  frames, so playback starts exactly on the chosen frame.
- Only a few operations need re-encoding. **Crop**, **resize**,
  **compression** and **text overlays** re-encode the video, and a **speed change** re-encodes the
  audio. Both use the hardware encoders and
  decoders of the browser (WebCodecs). The panel tells you which path the
  save will take: "Lossless fast copy", or what will be re-encoded.

## How it is built

| Part | Technology |
| --- | --- |
| MP4/MOV demuxer, muxer, cut planner | Rust compiled to WebAssembly (`core/`) |
| Time stretching (WSOLA) and resampling | Rust compiled to WebAssembly (`core/src/dsp.rs`) |
| Video and audio decoding and encoding | The browser's built-in WebCodecs |
| User interface | Plain HTML, CSS and JavaScript (`web/`) |
| Offline desktop launcher | Rust, standard library only (`launcher/`) |

There are no runtime dependencies. In particular there is no ffmpeg. The
WebAssembly core runs in a Web Worker and reads the file through
`FileReaderSync`. The output is streamed to disk.

## Saving

- **Chrome and Edge:** a "Save as" dialog opens, and the file is written
  straight to the chosen location as it is produced.
- **Firefox and Safari:** the file is written to the browser's private
  storage (OPFS) and then downloaded with the chosen name. This path is
  implemented but has only been tested in Chrome so far. Very large outputs
  may hit the browser's storage quota.
- **Offline file in Firefox or Safari:** the private storage is not available
  to pages opened from disk, so the file is built in memory and downloaded.

## Install it locally (use it offline)

The whole app also comes as **one self-contained file**,
[`movie-sniper.html`](docs/movie-sniper.html) (about 0.5 MB). It contains the
page, the scripts and the WebAssembly core. It needs no internet connection,
no server and no installation.

1. **Download the file.** Use one of these:
   - Right-click this link and choose **Save Link As…**:
     https://blog.giugliano.info/movie_sniper/movie-sniper.html
   - Or open
     [docs/movie-sniper.html on GitHub](https://github.com/mgiugliano/movie_sniper/blob/main/docs/movie-sniper.html)
     and click the **Download raw file** button.

   Keep the name `movie-sniper.html` and save it anywhere, for example in
   your Documents or Applications folder.
2. **Open it.** Double-click the file, or drag it into a browser window. It
   opens from `file://` and works exactly like the online version.
   **Chrome or Edge** is recommended; you can set one of them as the default
   app for this file (on macOS: right-click → Get Info → Open with).
3. Optional: bookmark the page, or keep the file on your desktop, to start
   it quickly next time.

Notes:

- Use the single file `movie-sniper.html`. Saving the online page with the
  browser's **File → Save Page As** does **not** work, because browsers block
  the separate script and WebAssembly files of a page opened from disk.
- Saving from the offline file: in Chrome and Edge the **Save** button opens a
  "Save as" dialog and writes straight to disk, as online. In Firefox and
  Safari the result is built in memory and then downloaded, so very large
  outputs need enough free memory.
- To update, download the file again.

### Alternative: the standalone launcher

The launcher is a single executable that contains the whole app. It serves
the app on `127.0.0.1` and opens it in your browser (as an app window when
Chrome or Edge is installed). Build it from source:

```sh
./build.sh                      # builds everything (needs Rust and wasm-pack)
./target/release/movie-sniper   # starts the app
```

Options: `--port N` and `--no-open`.

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| Space | Play or pause |
| ← and → | Previous or next frame (with Shift: 10 frames) |
| I and O | Set the start or the end at the current frame |
| Home and End | Go to the start or the end of the selection |
| C | Toggle crop |

## Limitations

- Input must be an ISO media file (MP4, MOV, M4V, M4A or 3GP). Matroska
  (MKV, WebM), AVI and other containers are not supported yet.
- Cropping needs a browser that can decode the source codec with WebCodecs.
  HEVC decoding depends on the operating system and the hardware.
- With a speed change, transients in the audio can shift by up to about
  12 ms. This is inherent to time stretching and well below what is
  noticeable as lip-sync error.
- Re-encoded video (crop) is written as H.264 when the browser supports it,
  even if the source was HEVC. HEVC, VP9 and AV1 are fallbacks.
- A speed-up of the video without a crop copies every frame, so 4× of a
  30 fps video becomes a 120 fps file.
- Encrypted (DRM) files cannot be processed.
- Tested in Chrome on macOS. Edge should behave the same. Firefox and
  Safari are untested.

## Tests

```sh
cargo test -p msnip-core --release   # DSP unit tests
sh tests/gen_media.sh                # test videos (needs ffmpeg, test only)
python3 tests/check_copy.py          # lossless cuts, checked frame by frame
cd tests && npm install && cd ..
node tests/e2e.mjs                   # end-to-end tests in headless Chrome
BASE=file://$PWD/docs/movie-sniper.html node tests/e2e.mjs   # same, offline single file
```

The lossless tests check that every output frame is bit-identical to the
source frame at the same time. The end-to-end tests check crop accuracy
(PSNR against the cropped source), audio length, pitch and click timing, and
that the browser output is byte-identical to the native output.

## License

MIT
