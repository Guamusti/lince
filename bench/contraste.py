"""
Dibuja la primera página de muchos PDFs con Lince y con MuPDF y ordena por diferencia.

    python bench/contraste.py CARPETA [--peor 40] [--hoja hoja.png] [--filtro texto]

Sirve para encontrar lo que falta o está mal con PDFs de verdad (por ejemplo, el corpus de pruebas de
pdf.js: github.com/mozilla/pdf.js, test/pdfs). MuPDF no es la verdad, solo otra opinión: suaviza de otra
manera, así que se compara tras reducir las dos imágenes a la cuarta parte.
"""
import argparse, concurrent.futures, glob, json, os, subprocess, sys, tempfile

import numpy as np
from PIL import Image

AQUI = os.path.dirname(os.path.abspath(__file__))
EXE = os.path.join(os.path.dirname(AQUI), "target", "release", "lince-arena" + (".exe" if os.name == "nt" else ""))
LADO = 800

MUPDF = """
import sys, fitz
fitz.TOOLS.mupdf_display_errors(False)
d = fitz.open(sys.argv[1])
if d.needs_pass and not d.authenticate(""): sys.exit(3)
p = d[0]
w, h = float(sys.argv[3]), float(sys.argv[4])
x = p.get_pixmap(matrix=fitz.Matrix(w / p.rect.width, h / p.rect.height), alpha=False)
x.save(sys.argv[2])
"""


def reducir(im):
    h, w, _ = im.shape
    h, w = h // 4 * 4, w // 4 * 4
    return im[:h, :w].reshape(h // 4, 4, w // 4, 4, 3).mean((1, 3))


def uno(f):
    n = os.path.basename(f)
    r = {"n": n, "f": f, "dif": None, "nota": ""}
    with tempfile.TemporaryDirectory() as t:
        try:
            p = subprocess.run([EXE, f, str(LADO), t + "/l", "1"], capture_output=True, timeout=60)
        except subprocess.TimeoutExpired:
            r["nota"] = "LINCE SE CUELGA"
            return r
        r["nota"] = p.stderr.decode("utf8", "replace").strip()[-150:]
        if p.returncode not in (0, 1):
            r["nota"] = f"CIERRE {p.returncode} " + r["nota"]
            return r
        if not os.path.exists(t + "/l_p1.ppm"):
            r["nota"] = "error " + p.stdout.decode("utf8", "replace").strip().splitlines()[-1][:200]
            r["sin"] = True
            a = None
        else:
            a = np.asarray(Image.open(t + "/l_p1.ppm").convert("RGB")).astype(float)
            r["s"] = json.loads(p.stdout.decode("utf8", "replace").splitlines()[-1])["s"]
        h, w = a.shape[:2] if a is not None else (LADO, LADO)
        try:
            m = subprocess.run([sys.executable, "-I", "-c", MUPDF, f, t + "/m.png", str(w), str(h)], capture_output=True, timeout=60)
            if m.returncode or not os.path.exists(t + "/m.png"):
                r["nota"] += " | MuPDF tampoco"
                return r
            b = np.asarray(Image.open(t + "/m.png").convert("RGB")).astype(float)
        except subprocess.TimeoutExpired:
            r["nota"] += " | MuPDF se cuelga"
            return r
        if a is None:
            a = np.full_like(b, 128)
        h, w = min(a.shape[0], b.shape[0]), min(a.shape[1], b.shape[1])
        a, b = a[:h, :w], b[:h, :w]
        if min(h, w) < 4:
            return r
        d = np.abs(reducir(a) - reducir(b))
        r["dif"] = float(d.mean())
        r["ims"] = (a.astype(np.uint8), b.astype(np.uint8))
    return r


def main():
    sys.stdout.reconfigure(encoding="utf8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("carpeta")
    ap.add_argument("--peor", type=int, default=40)
    ap.add_argument("--desde", type=int, default=0)
    ap.add_argument("--hoja")
    ap.add_argument("--filtro", default="")
    ap.add_argument("--sin-avisos", action="store_true", help="solo los que Lince cree haber dibujado bien")
    a = ap.parse_args()
    fs = sorted(f for f in glob.glob(os.path.join(a.carpeta, "**", "*.pdf"), recursive=True) if a.filtro in f)
    with concurrent.futures.ThreadPoolExecutor(8) as ex:
        rs = list(ex.map(uno, fs))
    malos = [r for r in rs if "CUELGA" in r["nota"] or "CIERRE" in r["nota"]]
    for r in malos:
        print(f"  {r['n']}: {r['nota']}")
    con = sorted((r for r in rs if r["dif"] is not None), key=lambda r: -r["dif"])
    if a.sin_avisos:
        con = [r for r in con if not r["nota"]]
    v = con[a.desde:a.desde + a.peor]
    for i, r in enumerate(v):
        print(f"  {i + a.desde:3d} {r['dif']:6.2f} {r.get('s', 0):6.2f}s {r['n']:44s} {r['nota']}")
    d = [r["dif"] for r in con]
    print(f"{len(fs)} PDFs, {len(con)} comparados: mediana {np.median(d):.2f}, >1: {sum(x > 1 for x in d)}, >3: {sum(x > 3 for x in d)}, >10: {sum(x > 10 for x in d)}; caídas {len(malos)}")
    lentos = sorted((r for r in rs if r.get("s", 0) > 0.7), key=lambda r: -r["s"])[:10]
    print("lentos:", ", ".join(f"{r['n']} {r['s']:.1f}s" for r in lentos))
    if a.hoja and v:
        T, col = 300, 3
        filas = (len(v) + col - 1) // col
        W = Image.new("RGB", (col * (2 * T + 12), filas * (T + 14)), (90, 90, 120))
        from PIL import ImageDraw
        dib = ImageDraw.Draw(W)
        for i, r in enumerate(v):
            x, y = i % col * (2 * T + 12), i // col * (T + 14)
            for k, im in enumerate(r["ims"]):
                m = Image.fromarray(im)
                m.thumbnail((T, T))
                W.paste(m, (x + k * (T + 2), y + 12))
            dib.text((x + 2, y), f"{i + a.desde} {r['n'][:50]} {r['dif']:.1f}", fill=(255, 255, 255))
        W.save(a.hoja)


if __name__ == "__main__":
    main()
