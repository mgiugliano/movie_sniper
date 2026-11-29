import json, subprocess, sys
for f in sys.argv[1:]:
    r = subprocess.run(["target/release/msnip-cli", "info", f], capture_output=True, text=True)
    if r.returncode:
        print("==", f, "ERROR", r.stderr.strip()); continue
    d = json.loads(r.stdout)
    print("==", f.split("/")[-1], d["format"], round(d["duration"], 4), "frag" if d["fragmented"] else "", d["warnings"])
    for t in d["tracks"]:
        c = t["codec"]
        print("  ", t["kind"], c["name"], c["webcodecs"], t["samples"], t["sync_samples"], round(t["fps"], 3),
              t["display_width"], t["display_height"], "rot", t["rotation"], "start", round(t["start"], 4), "dur", round(t["duration"], 4), c["channels"] or "", c["sample_rate"] or "")
