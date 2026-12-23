"""
Uso diario: abre y dibuja la primera página de una carpeta de PDFs corrientes con Lince, PDFium (el
motor de Chrome) y MuPDF, y compara tiempos y dibujo.

    python bench/reales.py CARPETA SALIDA.json [--lado 1200] [--max N] [--binario RUTA]

La carpeta de referencia es el primer lote de SafeDocs (1000 PDFs recogidos de la web en 2021):
https://digitalcorpora.org/cc-main-2021-31-pdf-untruncated/ (no se guarda en el repo).

Son ficheros de desconocidos: PDFium y MuPDF van en un proceso aparte, que se reinicia si se cuelga
o se cae. Lince es un proceso nuevo por fichero, con todos los hilos y con uno. Se mide abrir más
dibujar, sin arrancar el proceso ni guardar la imagen. De cada motor, la mejor de dos.
«diferencia» es la media por canal (0-255) respecto a PDFium; la de MuPDF sirve de vara de medir.
"""
import argparse, json, multiprocessing as mp, os, statistics, subprocess, sys, tempfile, time

import numpy as np

AQUI = os.path.dirname(os.path.abspath(__file__))
TOPE = 30


def obrero(motor, lado, tubo):
    if motor == "pdfium":
        import pypdfium2 as p
        def una(ruta):
            t = time.perf_counter()
            d = p.PdfDocument(ruta)
            pag = d[0]
            w, h = pag.get_size()
            im = pag.render(scale=lado / max(w, h))
            t = time.perf_counter() - t
            a = im.to_numpy()[:, :, :3][:, :, ::-1].copy() if im.n_channels >= 3 else np.repeat(im.to_numpy().reshape(im.height, im.width, 1), 3, 2)
            d.close()
            return t, a
    else:
        import pymupdf as m
        m.TOOLS.mupdf_display_errors(False)
        m.TOOLS.mupdf_display_warnings(False)
        def una(ruta):
            t = time.perf_counter()
            d = m.open(ruta)
            pag = d[0]
            e = lado / max(pag.rect.width, pag.rect.height)
            im = pag.get_pixmap(matrix=m.Matrix(e, e), alpha=False)
            t = time.perf_counter() - t
            a = np.frombuffer(im.samples, np.uint8).reshape(im.height, im.width, 3).copy()
            d.close()
            m.TOOLS.store_shrink(100)
            return t, a
    tubo.send("listo")
    while True:
        ruta = tubo.recv()
        try:
            a, b = una(ruta), una(ruta)
            tubo.send((min(a[0], b[0]), b[1]))
        except Exception as error:
            tubo.send(str(error)[:120])


class Ajeno:
    def __init__(self, motor, lado):
        self.motor, self.lado, self.p = motor, lado, None

    def dibujar(self, ruta):
        if not self.p:
            self.tubo, otro = mp.Pipe()
            self.p = mp.Process(target=obrero, args=(self.motor, self.lado, otro), daemon=True)
            self.p.start()
            otro.close()
            self.tubo.recv()
        try:
            self.tubo.send(ruta)
            if not self.tubo.poll(TOPE * 2):
                raise TimeoutError("no acaba")
            return self.tubo.recv()
        except (TimeoutError, EOFError, OSError) as error:
            self.p.kill()
            self.p = None
            return "no acaba" if isinstance(error, TimeoutError) else "se cae"


def lince(binario, ruta, lado, base, hilos):
    mejor = None
    entorno = {**os.environ, **({"LINCE_HILOS": str(hilos)} if hilos else {})}
    ppm = base + "_p1.ppm"
    for _ in range(2):
        try:
            r = subprocess.run([binario, ruta, str(lado), base, "1"], capture_output=True, timeout=TOPE, env=entorno)
        except subprocess.TimeoutExpired:
            return "no acaba"
        pasos = [json.loads(x) for x in r.stdout.decode("utf8", "replace").splitlines() if x.startswith("{")]
        s = {p["paso"]: p.get("s") for p in pasos}
        if s.get("pagina") is None or not os.path.exists(ppm):
            return next((p["error"] for p in pasos if p.get("error")), f"código {r.returncode}")[:120]
        t = s["abrir"] + s["pagina"]
        mejor = t if mejor is None else min(mejor, t)
    with open(ppm, "rb") as f:
        _, medida, _, px = f.read().split(b"\n", 3)
    os.remove(ppm)
    w, h = map(int, medida.split())
    return mejor, np.frombuffer(px, np.uint8).reshape(h, w, 3)


def distancia(a, b):
    h, w = min(a.shape[0], b.shape[0]), min(a.shape[1], b.shape[1])
    if abs(a.shape[0] - b.shape[0]) > 2 or abs(a.shape[1] - b.shape[1]) > 2:
        return None
    return round(float(np.abs(a[:h, :w].astype(np.int16) - b[:h, :w]).mean()), 3)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("carpeta")
    ap.add_argument("salida")
    ap.add_argument("--lado", type=int, default=1200)
    ap.add_argument("--max", type=int, default=0)
    ap.add_argument("--binario", default=os.path.join(os.path.dirname(AQUI), "target", "release", "lince-arena" + (".exe" if os.name == "nt" else "")))
    a = ap.parse_args()
    rutas = sorted(os.path.join(a.carpeta, f) for f in os.listdir(a.carpeta) if f.endswith(".pdf"))
    rutas = rutas[: a.max or None]
    ajenos = {m: Ajeno(m, a.lado) for m in ("pdfium", "mupdf")}
    filas = []
    with tempfile.TemporaryDirectory() as tmp:
        base = os.path.join(tmp, "l")
        for i, ruta in enumerate(rutas):
            r = {"lince": lince(a.binario, ruta, a.lado, base, 0), "lince1": lince(a.binario, ruta, a.lado, base, 1)}
            r.update({m: x.dibujar(ruta) for m, x in ajenos.items()})
            fila = {"pdf": os.path.basename(ruta), "kb": os.path.getsize(ruta) // 1024}
            for m, v in r.items():
                fila[m] = {"error": v} if isinstance(v, str) else {"ms": round(v[0] * 1000, 3)}
                if m != "pdfium" and not isinstance(v, str) and not isinstance(r["pdfium"], str):
                    fila[m]["diferencia"] = distancia(v[1], r["pdfium"][1])
            filas.append(fila)
            if i % 100 == 99:
                print(i + 1, flush=True)
    with open(a.salida, "w", encoding="utf8") as f:
        json.dump(filas, f, ensure_ascii=False)
    motores = ("lince", "lince1", "pdfium", "mupdf")
    buenas = [f for f in filas if all("ms" in f[m] for m in motores)]
    print(len(filas), "PDFs;", len(buenas), "los dibujan todos")
    for m in motores:
        v = sorted(f[m]["ms"] for f in buenas)
        d = sorted(f[m]["diferencia"] for f in buenas if f[m].get("diferencia") is not None)
        q = lambda x, p: x[min(len(x) - 1, int(len(x) * p))]
        print(f"{m:7} fallos {sum('error' in f[m] for f in filas):3} | mediana {statistics.median(v):7.2f}  p95 {q(v, .95):8.2f}  p99 {q(v, .99):8.2f}  peor {v[-1]:8.0f}  suma {sum(v) / 1000:6.1f} s"
              + (f" | diferencia mediana {q(d, .5):.2f}  p95 {q(d, .95):.2f}" if d else "")
              + f" | el más rápido en {sum(f[m]['ms'] == min(f[x]['ms'] for x in motores if x != ('lince' if m == 'lince1' else 'lince1')) for f in buenas)}")


if __name__ == "__main__":
    main()
