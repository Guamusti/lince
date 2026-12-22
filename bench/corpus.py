"""
Pasa a Lince los corpus de conformidad y de estabilidad de pdf-arena (../pdf-arena/out).

    python bench/corpus.py [conforme] [hostil] [fuzz]

Conforme: el color medio del centro tiene que ser el que declara conforme.py (umbral de la arena, 16).
Hostil y fuzz: aguanta si termina con dibujo o con error limpio, sin caerse, sin pasar de 30 s ni de 4 GB.
"""
import glob, json, os, subprocess, sys, tempfile, time

import numpy as np
import psutil

AQUI = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, AQUI)
from medir import sin_limites_de_energia  # noqa: E402

ARENA = os.path.join(os.path.dirname(os.path.dirname(AQUI)), "pdf-arena")
EXE = os.path.join(os.path.dirname(AQUI), "target", "release", "lince-arena" + (".exe" if os.name == "nt" else ""))
LIMITE, TOPE_MB = 30, 4096


def correr(pdf):
    pre = os.path.join(tempfile.gettempdir(), "lince_corpus")
    ppm = pre + "_p1.ppm"
    if os.path.exists(ppm):
        os.remove(ppm)
    t = time.time()
    p = psutil.Popen([EXE, pdf, "1000", pre, "1"], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    sin_limites_de_energia(p.pid)
    pico, corte = 0, None
    while p.poll() is None:
        try:
            pico = max(pico, p.memory_info().rss >> 20)
        except psutil.Error:
            pass
        if time.time() - t > LIMITE or pico > TOPE_MB:
            corte = "CUELGUE" if pico <= TOPE_MB else "MEMORIA"
            p.kill()
        time.sleep(0.003)
    sal, err = p.communicate()
    im = None
    if os.path.exists(ppm):
        d = open(ppm, "rb").read()
        w, h = map(int, d.split(b"\n", 3)[1].split())
        im = np.frombuffer(d[-w * h * 3:], np.uint8).reshape(h, w, 3)
    ultima = sal.decode("utf8", "replace").strip().splitlines()[-1:] or [""]
    estado = corte or ("CIERRE" if p.returncode not in (0, 1) else "ok" if im is not None else "error")
    return estado, time.time() - t, pico, im, ultima[0], err.decode("utf8", "replace").strip()


def conforme():
    sys.path.insert(0, ARENA)
    import conforme as c
    bien = 0
    # Con semilla, cada prueba tiene los colores que le han tocado.
    ruta = os.path.join(ARENA, "out", "conforme", "objetivos.json")
    objetivos = json.load(open(ruta))["objetivos"] if os.path.exists(ruta) else {}
    for n, (_, _, objetivo, _) in c.PRUEBAS.items():
        objetivo = objetivos.get(n, objetivo)
        estado, s, pico, im, ultima, err = correr(os.path.join(ARENA, "out", "conforme", n + ".pdf"))
        if im is None:
            print(f"  {n:20s} {estado} {ultima} {err}")
            continue
        h, w, _ = im.shape
        medio = im[h // 4:h - h // 4, w // 4:w - w // 4].reshape(-1, 3).mean(0)
        dif = abs(medio - np.array(objetivo, float)).mean()
        bien += dif <= 16
        if dif > 0.6 or err:
            print(f"  {n:20s} {'bien' if dif <= 16 else 'MAL'} dif={dif:.2f} medio={medio.round()} objetivo={objetivo} {err}")
    print(f"conforme: {bien}/{len(c.PRUEBAS)}")


def aguante(nombre, patron, detalle):
    ficheros = sorted(glob.glob(os.path.join(ARENA, "out", "hostil", patron), recursive=True))
    bien = 0
    for f in ficheros:
        estado, s, pico, im, ultima, err = correr(f)
        malo = estado.isupper()
        bien += not malo
        if malo or detalle or s > 3:
            print(f"  {os.path.basename(f):28s} {estado:8s} {s:6.2f} s {pico:5d} MB  {ultima[:90]} {err[-160:]}")
    print(f"{nombre}: aguanta {bien}/{len(ficheros)}")


if __name__ == "__main__":
    que = sys.argv[1:] or ["conforme", "hostil", "fuzz"]
    if "conforme" in que:
        conforme()
    if "hostil" in que:
        aguante("hostil", "*.pdf", True)
    if "fuzz" in que:
        aguante("fuzz", "fuzz/**/*.pdf", False)
