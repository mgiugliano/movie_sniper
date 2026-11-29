"""Builds docs/movie-sniper.html: the whole app in ONE file (CSS, JavaScript,
worker and WebAssembly inlined), so it can be saved to disk and opened
directly from file:// without any server. Run by build.sh."""
import base64, pathlib, re, sys

root = pathlib.Path(__file__).resolve().parent.parent
web, pkg, docs = root / 'web', root / 'core' / 'pkg', root / 'docs'

def read(p): return p.read_text(encoding='utf-8')

def strip_imports(js):
    # Drop static relative imports (everything is concatenated into one module).
    return re.sub(r"^import\s[^;]*?from\s+'\./[^']+';\s*$", '', js, flags=re.M)

core = read(pkg / 'msnip_core.js')
assert 'export { initSync, __wbg_init as default };' in core
core = core.replace('export { initSync, __wbg_init as default };', 'const init = __wbg_init;')
wasm_b64 = base64.b64encode((pkg / 'msnip_core_bg.wasm').read_bytes()).decode()
policy = read(web / 'policy.js')
overlay = read(web / 'overlay.js')

def classic(js):
    # Module syntax -> classic script: Chrome refuses module workers from Blob
    # URLs on file:// pages, but runs classic ones.
    js = re.sub(r'^export\s+(?=(class|function|async function|const|let)\b)', '', js, flags=re.M)
    return js.replace('import.meta.url', 'self.location.href')

worker_src = '\n'.join([
    "self.__MSNIP_WASM = Uint8Array.from(atob('" + wasm_b64 + "'), (c) => c.charCodeAt(0));",
    classic(core), classic(policy), classic(overlay), classic(strip_imports(read(web / 'worker.js'))),
])
app_src = '\n'.join([
    "window.__MSNIP_WORKER_URL = URL.createObjectURL(new Blob([document.getElementById('msnip-worker').textContent], { type: 'text/javascript' }));",
    policy, overlay, strip_imports(read(web / 'app.js')),
])
for name, src in (('worker', worker_src), ('app', app_src)):
    if re.search(r'</script', src, re.I):
        sys.exit(f'{name} source contains "</script", cannot inline')
    if re.search(r"^(import|export)\s", src, re.M) and name == 'worker':
        sys.exit('worker source still has module syntax')
    if re.search(r"^import\s", src, re.M):
        sys.exit(f'{name} source still has an import statement')

# Parse-check both inlined scripts (catches duplicate top-level names).
import subprocess, tempfile
for name, src in (('worker', worker_src), ('app', app_src)):
    with tempfile.NamedTemporaryFile('w', suffix='.cjs' if name == 'worker' else '.mjs', delete=False, encoding='utf-8') as t:
        t.write(src)
    r = subprocess.run(['node', '--check', t.name], capture_output=True, text=True)
    pathlib.Path(t.name).unlink()
    if r.returncode:
        sys.exit(f'{name} bundle does not parse:\n{r.stderr}')

html = read(web / 'index.html')
css = read(web / 'style.css')
icon = base64.b64encode((web / 'icon.svg').read_bytes()).decode()
def sub_once(pattern, repl, s):
    out, n = re.subn(pattern, lambda m: repl, s, count=1)
    if n != 1: sys.exit('pattern not found: ' + pattern)
    return out
html = sub_once(r'<link rel="stylesheet" href="style\.css">', '<style>\n' + css + '\n</style>', html)
html = sub_once(r'<link rel="icon" href="icon\.svg" type="image/svg\+xml">', f'<link rel="icon" href="data:image/svg+xml;base64,{icon}" type="image/svg+xml">', html)
html = sub_once(r'<script type="module" src="app\.js"></script>',
    '<script type="text/plain" id="msnip-worker">' + worker_src + '</script>\n<script type="module">\n' + app_src + '\n</script>', html)
out = docs / 'movie-sniper.html'
out.write_text(html, encoding='utf-8')
print(f'{out.relative_to(root)}: {out.stat().st_size / 1e6:.2f} MB')
