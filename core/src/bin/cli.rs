//! Native test driver for the lossless (copy) export path.
//! Usage:
//!   msnip-cli info <in>
//!   msnip-cli cut <in> <out> <start> <end> [speed] [keep|mute|only]

use msnip_core::export::{Export, Op, Settings};
use msnip_core::source::{FileSource, Source};
use std::io::{Seek, SeekFrom, Write};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("usage: msnip-cli info <in> | cut <in> <out> <start> <end> [speed] [audio]");
        std::process::exit(2);
    }
    let src = FileSource::open(&a[2]).unwrap_or_else(|e| die(&e.0));
    let mv = msnip_core::mp4::parse(&src).unwrap_or_else(|e| die(&e.0));
    match a[1].as_str() {
        "info" => {
            println!("{}", serde_json::to_string_pretty(&msnip_core::info::movie_info(&mv)).unwrap());
        }
        "cut" => {
            let st = Settings {
                start: a[4].parse().unwrap(),
                end: a[5].parse().unwrap(),
                speed: a.get(6).map(|s| s.parse().unwrap()).unwrap_or(1.0),
                audio: a.get(7).cloned().unwrap_or_else(|| "keep".into()),
                crop: None,
                resolution: None,
                reencode: false,
            };
            let mut ex = Export::new(&mv, &st).unwrap_or_else(|e| die(&e.0));
            if !ex.summary.jobs.is_empty() {
                die("this export needs re-encoding (browser only)");
            }
            ex.plan().unwrap_or_else(|e| die(&e.0));
            let mut f = std::fs::File::create(&a[3]).unwrap();
            let mut buf = vec![0u8; 8 << 20];
            while let Some(op) = ex.next_op() {
                match op {
                    Op::Bytes(b) => f.write_all(&b).unwrap(),
                    Op::Copy { src: off, len } => {
                        let mut done = 0u64;
                        while done < len {
                            let n = ((len - done) as usize).min(buf.len());
                            src.read_at(off + done, &mut buf[..n]).unwrap();
                            f.write_all(&buf[..n]).unwrap();
                            done += n as u64;
                        }
                    }
                    Op::Patch { pos, bytes } => {
                        let cur = f.stream_position().unwrap();
                        f.seek(SeekFrom::Start(pos)).unwrap();
                        f.write_all(&bytes).unwrap();
                        f.seek(SeekFrom::Start(cur)).unwrap();
                    }
                    Op::External { .. } => die("unexpected external op"),
                }
            }
            println!("{}", serde_json::to_string(&ex.summary).unwrap());
        }
        _ => die("unknown command"),
    }
}

fn die(m: &str) -> ! {
    eprintln!("error: {}", m);
    std::process::exit(1)
}
