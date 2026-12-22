"""
Varios motores, uno contra otro, en el mismo equipo: abrir y dibujar cada sesión de la arena en un proceso nuevo,
alternándolos para que el calor y lo demás que haga la máquina les toque a todos por igual. Mediana en segundos.

    python bench/duelo.py lince=target/release/lince-arena teseo=RUTA [--veces 5] [--lado 1000] [--json SALIDA]

Los PDFs salen de ../pdf-arena/out (`python generar.py todos --semilla N`). Escribe una tabla en Markdown.
"""
import argparse, json, os, statistics, subprocess, sys, tempfile

AQUI = os.path.dirname(os.path.abspath(__file__))
PDFS = os.path.join(os.path.dirname(os.path.dirname(AQUI)), "pdf-arena", "out")
SESIONES = [(p, 1) for p in ("fractal", "gigapixel", "abismo", "malla", "infinito", "babel", "oraculo", "firmamento",
                             "enigma", "guiones", "ovillo", "cebolla", "helipuerto")]
SESIONES += [("infinito", 982335), ("infinito", 999999), ("babel", 2)]


def ruta(pdf):
    return os.path.join(PDFS, f"singularidad_{pdf}.pdf")


def una_vez(exe, pdf, pagina, lado, prefijo):
    """Los segundos de abrir y dibujar, o None si no la termina en 300 s, el tope de la arena."""
    try:
        p = subprocess.run([exe, ruta(pdf), str(lado), prefijo, str(pagina)], capture_output=True, timeout=300)
    except subprocess.TimeoutExpired:
        return None
    pasos = [json.loads(x) for x in p.stdout.decode("utf8").splitlines() if x.startswith("{")]
    s = {x["paso"]: x["s"] for x in pasos if "s" in x}
    return s["abrir"] + s["pagina"] if "abrir" in s and "pagina" in s else None


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("motores", nargs="+", metavar="nombre=ejecutable")
    ap.add_argument("--veces", type=int, default=5)
    ap.add_argument("--lado", type=int, default=1000)
    ap.add_argument("--json")
    a = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf8")
    motores = {n: os.path.abspath(e) for n, _, e in (m.partition("=") for m in a.motores)}
    print("| sesión | " + " | ".join(motores) + " |\n|---|" + "---:|" * len(motores), flush=True)
    sal = {}
    with tempfile.TemporaryDirectory() as tmp:
        for pdf, n in SESIONES:
            with open(ruta(pdf), "rb") as f:  # que nadie pague la primera lectura del disco
                while f.read(1 << 24):
                    pass
            v = {m: [] for m in motores}
            for _ in range(a.veces):
                for m, exe in motores.items():
                    if None not in v[m]:
                        v[m].append(una_vez(exe, pdf, n, a.lado, os.path.join(tmp, m)))
            r = {m: None if None in x else statistics.median(x) for m, x in v.items()}
            sal[f"{pdf}:{n}"] = {"mediana": r, "todas": v}
            print(f"| {pdf}:{n} | " + " | ".join("no termina" if s is None else f"{s:.3f}" for s in r.values()) + " |",
                  flush=True)
    suma = [sum(x["mediana"][m] or 0 for x in sal.values()) for m in motores]
    print("| **total** | " + " | ".join(f"**{s:.2f}**" for s in suma) + " |")
    if a.json:
        with open(a.json, "w", encoding="utf8") as f:
            json.dump(sal, f, ensure_ascii=False, indent=1)


if __name__ == "__main__":
    main()
