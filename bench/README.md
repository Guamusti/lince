# bench

Evolución del rendimiento de Lince, iteración a iteración, frente a pdf.js 4.10.38 (el motor que
usa hoy Paper Reader). Todo queda en un solo HTML con la historia completa: `evolucion.html`.

```sh
# una vez: pdf.js para comparar
cd bench/pdfjs && npm install && cd ../..
pip install psutil numpy

# tras cada iteración del motor
RUSTFLAGS="-C target-cpu=native" cargo build --release -p lince-arena
python bench/medir.py lince --iteracion "F3 · trazos"     # añade a historial.json
python bench/grafica.py                                    # regenera evolucion.html

# solo si cambian la máquina o los PDFs
python bench/medir.py pdfjs --iteracion "pdf.js 4.10.38 (Paper Reader)" --tope 300
```

- Sesiones: las de la arena que ya hay generadas en `../pdf-arena/out` (ver `SESIONES` en
  `medir.py`). Cada una en un proceso nuevo, mediana de 3 vueltas.
- Además del tiempo se guarda la memoria máxima y la **tinta** (% de píxeles no blancos): una
  página en blanco no cuenta como «rápida». El HTML lo avisa en cada gráfico.
- Medir sin nada pesado en marcha (ni compilaciones, ni Defender analizando un `target/` recién
  hecho): el mismo binario puede ir el doble de lento. `medir.py` lanza el proceso con prioridad
  alta y sin EcoQoS en Windows.
- `pdfjs/pdfjs-arena.mjs`: pdf.js con el protocolo de la arena (basado en su adaptador).
