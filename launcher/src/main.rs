//! Movie Sniper launcher: a single self-contained executable. It serves the
//! embedded web app on 127.0.0.1 (std only, no dependencies) and opens it in
//! the browser. Nothing is uploaded anywhere: the server only hands out the
//! app's own files; videos are read directly by the browser from disk.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};

include!(concat!(env!("OUT_DIR"), "/files.rs"));

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "json" | "webmanifest" => "application/json",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn handle(mut s: TcpStream) {
    let mut reader = BufReader::new(match s.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    });
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    // Drain headers.
    loop {
        let mut h = String::new();
        match reader.read_line(&mut h) {
            Ok(0) | Err(_) => break,
            Ok(_) if h == "\r\n" || h == "\n" => break,
            _ => {}
        }
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let path = target.split(['?', '#']).next().unwrap_or("/").trim_start_matches('/');
    let path = if path.is_empty() || path.ends_with('/') { format!("{}index.html", path) } else { path.to_string() };
    let file = FILES.iter().find(|(p, _)| *p == path);
    let (status, ctype, body): (&str, &str, &[u8]) = match (method, file) {
        ("GET" | "HEAD", Some((p, b))) => ("200 OK", mime(p), b),
        ("GET" | "HEAD", None) => ("404 Not Found", "text/plain", b"not found"),
        _ => ("405 Method Not Allowed", "text/plain", b"method not allowed"),
    };
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        status,
        ctype,
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    if method != "HEAD" {
        let _ = s.write_all(body);
    }
    let _ = s.flush();
}

fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    {
        // Prefer an app-style window in Chrome or Edge (full File System Access support).
        for app in ["Google Chrome", "Microsoft Edge", "Chromium", "Brave Browser"] {
            let ok = std::process::Command::new("open")
                .args(["-na", app, "--args", &format!("--app={}", url)])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                return;
            }
        }
        let _ = std::process::Command::new("open").arg(url).status();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd").args(["/C", "start", "", url]).status();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).status();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let no_open = args.iter().any(|a| a == "--no-open");
    let port: u16 = args
        .iter()
        .position(|a| a == "--port")
        .and_then(|i| args.get(i + 1))
        .and_then(|p| p.parse().ok())
        .unwrap_or(17321);
    if FILES.is_empty() {
        eprintln!("This build contains no web app files. Run ./build.sh first.");
        std::process::exit(1);
    }
    let listener = TcpListener::bind(("127.0.0.1", port))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .expect("cannot open a local port");
    let addr = listener.local_addr().unwrap();
    let url = format!("http://127.0.0.1:{}/", addr.port());
    println!("Movie Sniper is running at {}", url);
    println!("Everything stays on this computer. Press Ctrl+C to quit.");
    if !no_open {
        open_browser(&url);
    }
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || handle(stream));
    }
}
