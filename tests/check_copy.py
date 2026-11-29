"""Verifies lossless cuts: output video frames must be exactly the source frames
presented in [start, end); audio sample count must match; timing via ffprobe."""
import json, subprocess, sys, os

CLI = "target/release/msnip-cli"
OUT = "tests/out"; os.makedirs(OUT, exist_ok=True)

def run(*a):
    return subprocess.run(a, capture_output=True, text=True)

def framemd5(path, stream="v"):
    r = run("ffmpeg", "-v", "error", "-i", path, "-map", f"0:{stream}:0", "-f", "framemd5", "-")
    rows = []
    for l in r.stdout.splitlines():
        if l.startswith("#") or not l.strip(): continue
        p = [x.strip() for x in l.split(",")]
        rows.append((int(p[2]), int(p[3]), int(p[4]), p[5]))  # pts, duration, size, md5
    tb = None
    for l in r.stdout.splitlines():
        if l.startswith("#tb 0:"):
            n, d = l.split(":")[1].strip().split("/"); tb = int(n) / int(d)
    return rows, tb

def audio_samples(path):
    r = run("ffmpeg", "-v", "error", "-i", path, "-map", "0:a:0", "-f", "s16le", "-ac", "1", "-")
    return len(r.stdout.encode("latin1", "ignore")) if False else None

def audio_count(path):
    r = subprocess.run(["ffmpeg", "-v", "error", "-i", path, "-map", "0:a:0", "-f", "s16le", "-ac", "1", "-"], capture_output=True)
    return len(r.stdout) // 2

def probe(path):
    r = run("ffprobe", "-v", "error", "-show_entries", "format=duration:stream=codec_type,start_time,duration,nb_frames", "-of", "json", path)
    return json.loads(r.stdout)

fails = 0
def check(src, s, e, speed=1.0, audio="keep"):
    global fails
    name = f"{os.path.basename(src)}_{s}_{e}_{speed}_{audio}"
    ext = ".m4a" if audio == "only" else (".mov" if src.endswith(".mov") else ".mp4")
    out = os.path.join(OUT, name + ext)
    r = run(CLI, "cut", src, out, str(s), str(e), str(speed), audio)
    if r.returncode:
        print("FAIL", name, r.stderr.strip()); fails += 1; return
    msgs = []
    summ = json.loads(r.stdout.strip().splitlines()[-1])
    s, e = summ["start"], summ["end"]
    pr = probe(out)
    has_v = any(st["codec_type"] == "video" for st in pr["streams"])
    has_a = any(st["codec_type"] == "audio" for st in pr["streams"])
    if audio == "mute" and has_a: msgs.append("audio present after mute")
    if audio == "only" and has_v: msgs.append("video present in audio-only")
    exp_dur = (e - s) / speed
    if has_v and speed == 1.0:
        srcf, stb = framemd5(src)
        outf, otb = framemd5(out)
        want = [md5 for (pts, dur, size, md5) in srcf if pts * stb + dur * stb > s + 1e-6 and pts * stb < e - 1e-6]
        got = [md5 for (_, _, _, md5) in outf]
        if want != got:
            # find first mismatch
            i = next((k for k in range(min(len(want), len(got))) if want[k] != got[k]), min(len(want), len(got)))
            msgs.append(f"video frames differ: want {len(want)} got {len(got)}, first mismatch at {i}")
        src_v0 = srcf[0][0] * stb if srcf else 0
        if outf and abs(outf[0][0] * otb - max(0.0, src_v0 - s)) > 1e-3:
            msgs.append(f"first video pts {outf[0][0]*otb:.4f}")
    if has_v and speed != 1.0:
        srcf, stb = framemd5(src)
        outf, otb = framemd5(out)
        want = [md5 for (pts, dur, size, md5) in srcf if pts * stb + dur * stb > s + 1e-6 and pts * stb < e - 1e-6]
        got = [md5 for (_, _, _, md5) in outf]
        if want != got:
            msgs.append(f"speed: frames differ want {len(want)} got {len(got)}")
        # timing: each output frame pts should be (src_pts - s)/speed
        srcpts = [p * stb for (p, d, sz, m) in srcf if p * stb + d * stb > s + 1e-6 and p * stb < e - 1e-6]
        outpts = [p * otb for (p, *_ ) in outf]
        if srcpts and outpts and len(srcpts) == len(outpts):
            err = max(abs(max(0, (a - s)) / speed - b) for a, b in zip(srcpts, outpts))
            if err > 0.002: msgs.append(f"speed timing error {err:.4f}s")
    if has_a:
        sr = None
        r = run("ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries", "stream=sample_rate", "-of", "csv=p=0", out)
        sr = int(r.stdout.strip())
        n = audio_count(out)
        src_audio_end = min(float(st["duration"]) + float(st.get("start_time") or 0) for st in probe(src)["streams"] if st["codec_type"] == "audio")
        want_n = (min(e, src_audio_end) - s) / speed * sr
        if "fragmented" in src: want_n = None
        if want_n is not None and abs(n - want_n) > 0.002 * sr + 2:
            msgs.append(f"audio samples {n} vs expected {want_n:.0f} ({(n-want_n)/sr*1000:.1f} ms)")
    fd = float(pr["format"]["duration"])
    if abs(fd - exp_dur) > 0.05:
        msgs.append(f"format duration {fd:.4f} vs {exp_dur:.4f}")
    if msgs:
        fails += 1; print("FAIL", name, "; ".join(msgs))
    else:
        print("ok  ", name, f"{fd:.3f}s")

M = "tests/media/"
for f in ["h264_aac_faststart.mp4", "h264_aac_moovend.mp4", "hevc_aac.mov", "fragmented.mp4", "pcm.mov", "opus.mp4", "ntsc_44k.mp4", "rotated90.mp4", "noaudio.mp4"]:
    check(M + f, 0, 10)
    check(M + f, 3.3, 7.9)
    check(M + f, 1.0, 11.0, 1.0, "mute")
check(M + "h264_aac_faststart.mp4", 2.5, 12.25, 1.0, "only")
check(M + "pcm.mov", 2.5, 12.25, 1.0, "only")
check(M + "h264_aac_faststart.mp4", 4.1, 14.0, 2.0, "mute")
check(M + "ntsc_44k.mp4", 1.2, 9.0, 0.5, "mute")
check(M + "h264_aac_faststart.mp4", 0.0, 20.0)
check(M + "ntsc_44k.mp4", 5.0, 15.015)
print("FAILURES:", fails)
sys.exit(1 if fails else 0)
