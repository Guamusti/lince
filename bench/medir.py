"""
Mide un motor (Linze o pdf.js) en las sesiones de la arena y añade el resultado a historial.json.

    python bench/medir.py linze --iteracion "F2 · árbol paralelo" [--binario RUTA] [--commit SHA]
    python bench/medir.py pdfjs --iteracion "referencia"

Cada sesión es un proceso nuevo, como en la arena: abrir el PDF y dibujar una página con el lado
mayor a 1000 px. Se guardan los tiempos del protocolo (abrir y página, sin escribir el PPM), la
memoria máxima del proceso y el porcentaje de píxeles no blancos («tinta»), para no confundir
«rápido» con «no dibuja nada». Mediana de --repeticiones; si una vez pasa de 20 s, no se repite.
"""
import argparse, datetime, json, os, platform, statistics, subprocess, sys, time

import numpy as np
import psutil

AQUI = os.path.dirname(os.path.abspath(__file__))
RAIZ = os.path.dirname(AQUI)
ARENA = os.path.join(os.path.dirname(RAIZ), "pdf-arena", "out")
HISTORIAL = os.path.join(AQUI, "historial.json")

# (id, fichero en pdf-arena/out, página): las sesiones de la arena que ya generamos.
SESIONES = [
    ("guiones", "singularidad_guiones.pdf", 1),
    ("helipuerto", "singularidad_helipuerto.pdf", 1),
    ("infinito p1", "singularidad_infinito.pdf", 1),
    ("infinito p517283", "singularidad_infinito.pdf", 517283),
    ("infinito p999999", "singularidad_infinito.pdf", 999999),
    ("fractal", "singularidad_fractal.pdf", 1),
    ("gigapixel", "singularidad_gigapixel.pdf", 1),
    ("abismo", "singularidad_abismo.pdf", 1),
    ("malla", "singularidad_malla.pdf", 1),
    ("babel p1", "singularidad_babel.pdf", 1),
    ("babel p2", "singularidad_babel.pdf", 2),
    ("oraculo", "singularidad_oraculo.pdf", 1),
    ("firmamento", "singularidad_firmamento.pdf", 1),
    ("enigma", "singularidad_enigma.pdf", 1),
    ("ovillo", "singularidad_ovillo.pdf", 1),
    ("cebolla", "singularidad_cebolla.pdf", 1),
]
LADO = 1000


def semilla(pdf):
    with open(pdf, "rb") as f:
        for linea in f.read(200).split(b"\n"):
            if linea.startswith((b"%%semilla", b"%ronda")):
                v = linea.split()[1].decode("latin1")
                return int(v) if v.isdigit() else v
    return None


def tinta(ppm):
    """Porcentaje de píxeles que no son blanco puro."""
    try:
        with open(ppm, "rb") as f:
            d = f.read()
    except OSError:
        return None
    px = np.frombuffer(d.split(b"\n", 3)[3], dtype=np.uint8)
    px = px[: len(px) // 3 * 3].reshape(-1, 3)
    if not len(px):
        return None
    return round(100 * float((px != 255).any(axis=1).mean()), 3)


def sin_limites_de_energia(pid):
    """En Windows: prioridad alta y sin EcoQoS, para que el proceso medido no acabe en los núcleos
    de eficiencia por lanzarse desde una ventana sin foco. En otros sistemas, nada."""
    if os.name != "nt":
        return
    import ctypes
    import ctypes.wintypes as w

    class Limites(ctypes.Structure):
        _fields_ = [("Version", w.ULONG), ("ControlMask", w.ULONG), ("StateMask", w.ULONG)]

    k = ctypes.WinDLL("kernel32")
    h = k.OpenProcess(0x0200 | 0x1000, False, pid)  # SET_INFORMATION | QUERY_LIMITED_INFORMATION
    if h:
        lim = Limites(1, 0x1 | 0x4, 0)  # EXECUTION_SPEED | IGNORE_TIMER_RESOLUTION: sin limitar
        k.SetProcessInformation(h, 4, ctypes.byref(lim), ctypes.sizeof(lim))  # ProcessPowerThrottling
        k.CloseHandle(h)


def una_vez(cmd, prefijo, tope):
    t0 = time.time()
    alta = 0x80 if os.name == "nt" else 0  # HIGH_PRIORITY_CLASS
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, creationflags=alta)
    sin_limites_de_energia(p.pid)
    pico = 0
    proc = psutil.Process(p.pid)
    while p.poll() is None:
        try:
            rss = proc.memory_info().rss + sum(c.memory_info().rss for c in proc.children(recursive=True))
            pico = max(pico, rss)
        except psutil.Error:
            pass
        if time.time() - t0 > tope:
            for c in proc.children(recursive=True):
                c.kill()
            p.kill()
            p.wait()
            return {"estado": "tope", "pared": tope, "pico_mb": round(pico / 2**20)}
        time.sleep(0.02)
    sal = p.stdout.read().decode("utf8", "replace").splitlines()
    r = {"pared": round(time.time() - t0, 4), "pico_mb": round(pico / 2**20)}
    for linea in sal:
        try:
            e = json.loads(linea)
        except ValueError:
            continue
        if e.get("paso") == "motor":
            r["motor"], r["version"] = e.get("nombre"), e.get("version")
        elif e.get("paso") == "abrir":
            if "error" in e:
                r.update(estado="error", error=e["error"])
            else:
                r["abrir"] = e["s"]
        elif e.get("paso") == "pagina":
            if "error" in e:
                r.update(estado="error", error=e["error"])
            else:
                r["pagina"] = e["s"]
    if "pagina" in r and "abrir" in r:
        r["estado"] = "ok"
        r["total"] = round(r["abrir"] + r["pagina"], 6)
    r.setdefault("estado", "error")
    return r


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("motor", choices=["linze", "lince", "pdfjs"])
    ap.add_argument("--iteracion", required=True, help="nombre corto de la iteración, p. ej. «F2 · árbol paralelo»")
    ap.add_argument("--binario", help="linze-arena (por defecto, target/release del repo)")
    ap.add_argument("--commit", help="commit medido (por defecto, HEAD)")
    ap.add_argument("--repeticiones", type=int, default=3)
    ap.add_argument("--tope", type=float, default=120, help="segundos por sesión")
    ap.add_argument("--tmp", default=os.environ.get("TEMP", "/tmp"))
    a = ap.parse_args()

    es_propio = a.motor in ("linze", "lince")
    if es_propio:
        exe = a.binario or os.path.join(RAIZ, "target", "release", "linze-arena" + (".exe" if os.name == "nt" else ""))
        base = [exe]
        commit = a.commit or subprocess.run(["git", "-C", RAIZ, "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip()
    else:
        base = ["node", "--max-old-space-size=16000", os.path.join(AQUI, "pdfjs", "pdfjs-arena.mjs")]
        commit = None

    entrada = {
        "iteracion": a.iteracion,
        "motor": "Linze" if es_propio else "pdf.js",
        "commit": commit,
        "fecha": datetime.datetime.now().isoformat(timespec="minutes"),
        "maquina": f"{platform.system()} {platform.machine()}, {psutil.cpu_count()} hilos",
        "lado": LADO,
        "tope": a.tope,
        "sesiones": {},
    }
    prefijo = os.path.join(a.tmp, "linze_bench")
    for sid, fichero, pag in SESIONES:
        pdf = os.path.join(ARENA, fichero)
        if not os.path.exists(pdf):
            print(f"  {sid}: falta {pdf}, se salta")
            continue
        cmd = base + [pdf, str(LADO), prefijo, str(pag)]
        vueltas = []
        for k in range(a.repeticiones):
            ppm = f"{prefijo}_p{pag}.ppm"
            if os.path.exists(ppm):
                os.remove(ppm)
            r = una_vez(cmd, prefijo, a.tope)
            if r["estado"] == "ok":
                r["tinta"] = tinta(ppm)
            vueltas.append(r)
            if r["estado"] != "ok" or r.get("total", 0) > 20:
                break
        buenas = [v for v in vueltas if v["estado"] == "ok"]
        if buenas:
            med = lambda k: round(statistics.median(v[k] for v in buenas), 6)
            res = {"estado": "ok", "abrir": med("abrir"), "pagina": med("pagina"), "total": med("total"),
                   "pico_mb": max(v["pico_mb"] for v in buenas), "tinta": buenas[0].get("tinta"), "n": len(buenas)}
        else:
            v = vueltas[0]
            res = {"estado": v["estado"], "error": v.get("error"), "pico_mb": v.get("pico_mb")}
        res["semilla"] = semilla(pdf)
        entrada["sesiones"][sid] = res
        entrada.setdefault("version", next((v.get("version") for v in vueltas if v.get("version")), None))
        print(f"  {sid:18s} {res['estado']:6s} total={res.get('total')}  pico={res.get('pico_mb')} MB  tinta={res.get('tinta')}%")

    hist = []
    if os.path.exists(HISTORIAL):
        with open(HISTORIAL, encoding="utf8") as f:
            hist = json.load(f)
    hist.append(entrada)
    with open(HISTORIAL, "w", encoding="utf8") as f:
        json.dump(hist, f, ensure_ascii=False, indent=1)
    print(f"añadido a {HISTORIAL} ({len(hist)} entradas)")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    main()
