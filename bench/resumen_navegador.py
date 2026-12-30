"""
Resume una medida de bench/navegador.mjs y la añade a bench/historial_navegador.json, que
bench/grafica.py dibuja al principio de evolucion.html.

    python bench/resumen_navegador.py SALIDA.json --iteracion "F10b · nombre" --commit SHA

Solo cuentan las páginas que dibujan los dos motores sin respaldo: así se comparan los mismos PDFs.
"""
import argparse, datetime, json, os

AQUI = os.path.dirname(os.path.abspath(__file__))
HISTORIAL = os.path.join(AQUI, "historial_navegador.json")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("medida")
    ap.add_argument("--iteracion", required=True)
    ap.add_argument("--commit", required=True)
    a = ap.parse_args()
    with open(a.medida, encoding="utf8") as f:
        filas = json.load(f)
    propio = lambda x: x.get("linze") or x.get("lince") or {}
    buenas = [x for x in filas if propio(x).get("propia")
              and (x.get("pdfjs") or {}).get("ms") is not None and propio(x).get("ms") is not None]
    entrada = {"iteracion": a.iteracion, "commit": a.commit,
               "fecha": datetime.datetime.fromtimestamp(os.path.getmtime(a.medida)).isoformat(timespec="minutes"),
               "pdfs": len(filas), "comparados": len(buenas),
               "respaldo": sum(1 for x in filas if propio(x).get("respaldo")),
               "gana_linze": sum(propio(x)["ms"] < x["pdfjs"]["ms"] for x in buenas)}
    for clave, leer in (("linze", lambda x: propio(x)["ms"]), ("pdfjs", lambda x: x["pdfjs"]["ms"])):
        ms = sorted(leer(x) for x in buenas)
        entrada[clave] = {"mediana": round(ms[len(ms) // 2], 2), "p95": round(ms[int(len(ms) * .95)], 2),
                          "suma": round(sum(ms), 1)}
    hist = []
    if os.path.exists(HISTORIAL):
        with open(HISTORIAL, encoding="utf8") as f:
            hist = json.load(f)
    hist.append(entrada)
    with open(HISTORIAL, "w", encoding="utf8") as f:
        json.dump(hist, f, ensure_ascii=False, indent=1)
    print(json.dumps(entrada, ensure_ascii=False))


if __name__ == "__main__":
    main()
