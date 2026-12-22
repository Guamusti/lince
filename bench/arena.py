"""
Pasa Lince por la arena de ../pdf-arena como lo haría ella: el tiempo de cada sesión, la diferencia con su respuesta
calculada, los testigos y las cuatro subpruebas de Interactividad.

    python bench/arena.py [--exe RUTA] [--veces 3] [--json SALIDA] [sesión...]

Las sesiones son «ovillo», «infinito:999999», «babel:2»… e «inter». Antes hay que generar los PDFs y las respuestas:

    cd ../pdf-arena && python generar.py todos --semilla N && python medir/referencia.py
"""
import argparse, json, math, os, statistics, subprocess, sys, tempfile

import psutil

AQUI = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, AQUI)
from medir import sin_limites_de_energia  # noqa: E402

ARENA = os.path.join(os.path.dirname(os.path.dirname(AQUI)), "pdf-arena")
sys.path.insert(0, os.path.join(ARENA, "medir"))
import arena  # noqa: E402

EXE = os.path.join(os.path.dirname(AQUI), "target", "release", "lince-arena" + (".exe" if os.name == "nt" else ""))
PDFS = ["fractal", "gigapixel", "abismo", "infinito", "malla", "babel", "oraculo", "firmamento", "enigma", "guiones",
        "ovillo", "cebolla", "helipuerto"]
SESIONES = [(p, 1) for p in PDFS] + [("infinito", arena.PAGINA_ALEATORIA), ("infinito", arena.PAGINA_HONDA), ("babel", 2)]
PREFIJO = os.path.join(tempfile.gettempdir(), "lince_arena")


def ruta(pdf):
    return os.path.join(ARENA, "out", f"singularidad_{pdf}.pdf")


def correr(exe, pdf, lado, paginas):
    """Los segundos de cada paso (y de «abrir») y el pico de memoria en MB."""
    alta = 0x80 if os.name == "nt" else 0
    p = subprocess.Popen([exe, ruta(pdf), str(lado), PREFIJO, *map(str, paginas)], stdout=subprocess.PIPE, creationflags=alta)
    sin_limites_de_energia(p.pid)
    ps, pico = psutil.Process(p.pid), 0
    while p.poll() is None:
        try:
            m = ps.memory_info()
            pico = max(pico, getattr(m, "peak_wset", m.rss))
            p.wait(0.005)
        except (psutil.Error, subprocess.TimeoutExpired):
            pass
    pasos = [json.loads(l) for l in p.stdout.read().decode("utf8").splitlines()]
    for x in pasos:
        if "error" in x:
            print("  ", pdf, x["error"])
    return {x.get("n", x["paso"]): x["s"] for x in pasos if "s" in x}, pico >> 20


def ppm(n):
    return f"{PREFIJO}_p{n}.ppm"


def interactividad(exe, veces):
    import interactividad as I
    sem = arena.semilla_de_ruta(ruta("pergamino"))
    lado = arena._generar().lado_ronda(sem)
    med = {k: [] for k in I.SUBPRUEBAS}
    difs = {}
    for _ in range(veces):
        t, _ = correr(exe, "pergamino", lado, I.SCROLL_PAGS)
        ms = [t[n] * 1000 for n in I.SCROLL_PAGS]
        med["salto"].append(ms[0])
        med["scroll"].append(sorted(ms[1:])[len(ms[1:]) // 2])
        difs["scroll"] = max(I.dif_pergamino(ppm(n), n, sem) or 0 for n in I.SCROLL_PAGS)
        med["zoom"].append(correr(exe, "pergamino", 4 * lado, [1])[0][1] * 1000)
        difs["zoom"] = I.dif_pergamino(ppm(1), 1, sem, reducir=4)
        med["gigante"].append(correr(exe, "abismo", lado, [1])[0][1] * 1000)
    notas = {}
    for k, (_, bueno, malo) in I.SUBPRUEBAS.items():
        ms = statistics.median(med[k])
        notas[k] = I.nota(ms, bueno, malo)
        print(f"  {k:8} {ms:8.2f} ms  nota {notas[k]:.3f}  dif {difs.get(k, '-')}")
    m = sum(notas.values()) / len(notas)
    print(f"interactividad {m:.3f}")
    return {"notas": notas, "ms": {k: statistics.median(v) for k, v in med.items()}, "media": m}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("sesiones", nargs="*")
    ap.add_argument("--exe", default=EXE)
    ap.add_argument("--veces", type=int, default=3)
    ap.add_argument("--json")
    a = ap.parse_args()
    exe = os.path.abspath(a.exe)
    ses = [(s.partition(":")[0], int(s.partition(":")[2] or 1)) for s in a.sesiones if s != "inter"]
    ses = ses if a.sesiones else SESIONES
    sal, cerca, total = {}, [], 0
    for pdf, n in ses:
        sem = arena.semilla_de_ruta(ruta(pdf))
        lado = arena._generar().lado_ronda(sem)
        v = [correr(exe, pdf, lado, [n]) for _ in range(a.veces)]
        s = min(t["abrir"] + t.get(n, math.inf) for t, _ in v)
        abrir = min(t["abrir"] for t, _ in v)
        dif = arena.diferencia(ppm(n), pdf, n, sem)
        t = arena.TESTIGOS.get(pdf)
        motivo = t(arena.leer_ppm(ppm(n)), sem) if t else None
        if dif is not None:
            cerca.append(max(0, 1 - dif / 16))
        total += s
        print(f"  {pdf + ':' + str(n):18} {s:7.3f} s (abrir {abrir:.3f})  {max(m for _, m in v):5} MB  dif {dif}"
              + (f"  TESTIGO: {motivo}" if motivo else ""), flush=True)
        sal[f"{pdf}:{n}"] = {"s": s, "abrir": abrir, "dif": dif, "testigo": motivo}
    if cerca:
        print(f"total {total:.3f} s; fidelidad {sum(cerca) / len(cerca):.4f} en {len(cerca)}")
    if not a.sesiones or "inter" in a.sesiones:
        sal["inter"] = interactividad(exe, a.veces)
    if a.json:
        with open(a.json, "w", encoding="utf8") as f:
            json.dump(sal, f, ensure_ascii=False, indent=1)


if __name__ == "__main__":
    main()
