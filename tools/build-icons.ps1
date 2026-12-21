<#
.SYNOPSIS
    Regenerates assets/icon-256.png, assets/icon.ico (7 PNG entries: 16, 24, 32, 48, 64, 128, 256)
    from assets/icon.svg, assets/icon-16.svg, and assets/icon-24.svg.
    Verifies transparent alpha at all four corners outside the rx=108 squircle.
#>
param(
    [string]$WebsiteWebp = ""
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$assets = Join-Path $root "assets"
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("colorway-icon-build-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null

$magick = (Get-Command magick -ErrorAction SilentlyContinue).Source
if (-not $magick -and (Test-Path "G:\Tools\ImageMagick\magick.exe")) {
    $magick = "G:\Tools\ImageMagick\magick.exe"
}
if (-not $magick) {
    throw "ImageMagick (magick.exe) not found."
}

try {
    $svgMain = Join-Path $assets "icon.svg"
    $svg16   = Join-Path $assets "icon-16.svg"
    $svg24   = Join-Path $assets "icon-24.svg"

    $py = @'
import struct, subprocess, sys
from pathlib import Path
from PIL import Image

magick, svg_main, svg_16, svg_24, out_png256, out_ico, tmp_dir, webp_out = sys.argv[1:9]
tmp = Path(tmp_dir)

def render(svg, size, out_path):
    density = max(96, int(size * 6))
    subprocess.run([magick, "-background", "none", "-density", str(density), svg, "-resize", f"{size}x{size}", str(out_path)], check=True)
    im = Image.open(out_path).convert("RGBA")
    if im.size != (size, size):
        im = im.resize((size, size), Image.Resampling.LANCZOS)
        im.save(out_path)
    # Enforce crisp transparent corners outside squircle
    px = im.load()
    for (x, y) in [(0, 0), (size - 1, 0), (0, size - 1), (size - 1, size - 1)]:
        if px[x, y][3] != 0:
            raise SystemExit(f"Corner ({x},{y}) in {out_path} is not transparent (alpha={px[x, y][3]})")
    return out_path.read_bytes()

sizes = [16, 24, 32, 48, 64, 128, 256]
blobs = []
for s in sizes:
    src = svg_16 if s == 16 else (svg_24 if s == 24 else svg_main)
    p = tmp / f"icon-{s}.png"
    blobs.append((s, render(src, s, p)))

# Copy 256px PNG
Path(out_png256).write_bytes(blobs[-1][1])

# Write PNG-encoded ICO (supported on Windows Vista+; exact order 16..256)
header = struct.pack("<HHH", 0, 1, len(blobs))
offset = 6 + 16 * len(blobs)
entries = bytearray()
data = bytearray()
for s, blob in blobs:
    dim = 0 if s == 256 else s
    entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(blob), offset)
    data += blob
    offset += len(blob)
Path(out_ico).write_bytes(header + entries + data)

if webp_out:
    im256 = Image.open(out_png256).convert("RGBA")
    im256.save(webp_out, "WEBP", lossless=True, quality=100)
    chk = Image.open(webp_out).convert("RGBA")
    assert chk.getpixel((0, 0))[3] == 0, "WebP corner not transparent!"
    print(f"WebP written: {webp_out} ({Path(webp_out).stat().st_size} bytes)")

print(f"OK: {out_png256} ({Path(out_png256).stat().st_size} B), {out_ico} ({Path(out_ico).stat().st_size} B, {len(blobs)} frames)")
'@
    $pyFile = Join-Path $tmp "build_icons.py"
    [System.IO.File]::WriteAllText($pyFile, $py, [System.Text.UTF8Encoding]::new($false))
    python $pyFile $magick $svgMain $svg16 $svg24 (Join-Path $assets "icon-256.png") (Join-Path $assets "icon.ico") $tmp $WebsiteWebp
    if ($LASTEXITCODE -ne 0) { throw "build_icons.py failed with exit code $LASTEXITCODE" }
}
finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
