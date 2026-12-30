"""
Pasa a Linze los corpus de conformidad y de estabilidad de pdf-arena (../pdf-arena/out).

    python bench/corpus.py [conforme] [hostil] [fuzz] [corrientes]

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
EXE = os.path.join(os.path.dirname(AQUI), "target", "release", "linze-arena" + (".exe" if os.name == "nt" else ""))
LIMITE, TOPE_MB = 30, 4096


def correr(pdf, lado=1000):
    pre = os.path.join(tempfile.gettempdir(), "linze_corpus")
    ppm = pre + "_p1.ppm"
    if os.path.exists(ppm):
        os.remove(ppm)
    t = time.time()
    p = psutil.Popen([EXE, pdf, str(lado), pre, "1"], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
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
    estado = corte or ("CIERRE" if p.returncode not in (0, 1) or b"panicked at" in err else "ok" if im is not None else "error")
    return estado, time.time() - t, pico, im, ultima[0], err.decode("utf8", "replace").strip()


def conforme():
    sys.path.insert(0, os.path.join(ARENA, "medir"))
    import conformidad as c
    pruebas, semilla = c.importar_pruebas()
    lado = c.arena._generar().lado_de(semilla)
    bien = 0
    for n, (_, _, objetivo, _) in pruebas.items():
        estado, s, pico, im, ultima, err = correr(os.path.join(c.CONFORME, n + ".pdf"), lado)
        if estado != "ok":
            print(f"  {n:20s} {estado} {ultima} {err}")
            continue
        if objetivo is None:
            peor = max(d for _, d in c.casillas_jbig2(n, semilla, im))
            bien += peor <= c.UMBRAL_JBIG2
            print(f"  {n:20s} peor casilla={peor:.4f} ({s:.3f} s)")
            continue
        medio = c.color_centro(im)
        dif = abs(medio - np.array(objetivo, float)).mean()
        bien += dif <= c.UMBRAL
        if dif > 0.6 or err:
            print(f"  {n:20s} {'bien' if dif <= 16 else 'MAL'} dif={dif:.2f} medio={medio.round()} objetivo={objetivo} {err}")
    print(f"conforme: {bien}/{len(pruebas)}")
    return bien == len(pruebas)


def corrientes():
    sys.path.insert(0, os.path.join(ARENA, "medir"))
    import paginas_corrientes as pc
    carpeta = os.environ.get("LINZE_CORRIENTES") or os.environ.get("LINCE_CORRIENTES", pc.CORPUS)
    with open(os.path.join(carpeta, "indice.json"), encoding="utf-8") as f:
        indice = json.load(f)
    bien = 0
    for i, datos in enumerate(indice["paginas"]):
        ruta = os.path.join(carpeta, f"p{i:02d}")
        estado, _, _, im, ultima, err = correr(ruta + ".pdf", indice["lado"])
        if estado != "ok":
            print(f"  p{i}: {estado} {ultima} {err}")
            continue
        a, b = pc.arena.encajar_como(im, pc.arena.leer_ppm(ruta + ".ppm"))
        dif = pc.corrientes.distintos(a, b) if a.shape == b.shape else 1.0
        if dif <= datos["umbral"]:
            bien += 1
        else:
            print(f"  p{i}: {dif:.2%} > {datos['umbral']:.2%} {datos['tipos']}")
    print(f"corrientes ({indice['semilla']}): {bien}/{len(indice['paginas'])}")
    return bien == len(indice["paginas"]) == pc.corrientes.PAGINAS


def aguante(nombre, patron, detalle):
    ficheros = sorted(glob.glob(os.path.join(ARENA, "out", "hostil", patron), recursive=True))
    if nombre == "hostil":
        sys.path.insert(0, ARENA)
        import hostil
        ficheros = [os.path.join(ARENA, "out", "hostil", n + ".pdf") for n in hostil.CASOS]
    if not ficheros or not all(map(os.path.isfile, ficheros)):
        raise SystemExit(f"Falta parte del corpus {nombre}")
    bien = 0
    for f in ficheros:
        estado, s, pico, im, ultima, err = correr(f)
        malo = estado.isupper()
        bien += not malo
        if malo or detalle or s > 3:
            print(f"  {os.path.basename(f):28s} {estado:8s} {s:6.2f} s {pico:5d} MB  {ultima[:90]} {err[-160:]}")
    print(f"{nombre}: aguanta {bien}/{len(ficheros)}")
    return bien == len(ficheros)


if __name__ == "__main__":
    que = sys.argv[1:] or ["conforme", "hostil", "fuzz"]
    resultados = []
    if "conforme" in que:
        resultados.append(conforme())
    if "hostil" in que:
        resultados.append(aguante("hostil", "*.pdf", True))
    if "fuzz" in que:
        resultados.append(aguante("fuzz", "fuzz/**/*.pdf", False))
    if "corrientes" in que:
        resultados.append(corrientes())
    sys.exit(0 if resultados and all(resultados) else 1)
