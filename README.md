# Lince

Motor de PDF propio en Rust, sin dependencias. Compite en [pdf-arena](https://pdf-arena.com) y, compilado a
WebAssembly, dibuja las páginas en Paper Reader. El contexto completo está en [`AGENTS.md`](AGENTS.md).

Licencia MIT.

## Estructura

```
crates/
  sintaxis/   lexer, objetos, parser, xref clásica y streams, object streams, árbol de páginas, cifrado, reparación
  filtros/    Flate, LZW, ASCII85, ASCIIHex, RunLength, CCITT, DCT, JBIG2 y JPEG 2000, en streaming
  funciones/  funciones tipo 0/2/3/4; el tipo 4 se compila a registros y se evalúa por lotes
  raster/     geometría f64, cobertura exacta, trazos, recortes, mosaicos, mezcla y composición
  fuentes/    TrueType, CFF, Type 1, CMaps, codificaciones y sustitutas de las 14 estándar
  interp/     intérprete: estado, color, sombreados, imágenes, grupos, máscaras, patrones, texto, capas, anotaciones
  lince/      API pública: Documento::abrir(fuente) → paginas(), dibujar(n, lado), dibujar_ventana(…)
arena/        binario lince-arena para pdf-arena (protocolo de medir/adaptadores/comun.h)
wasm/         el motor para el navegador, con una interfaz C mínima
bench/        medidas por iteración frente a pdf.js y contraste con otros motores
pruebas/      PDFs mínimos propios y contraejemplos
```

El núcleo no toca el sistema de ficheros ni crea hilos: lee mediante el trait `Fuente` y reparte el trabajo
mediante el trait `Ejecutor`. Solo `arena/` abre ficheros.

## Compilar y probar

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
RUSTFLAGS="-C target-cpu=native" cargo build --release -p lince-arena   # solo para medir
target/release/lince-arena FICHERO.pdf 1000 /tmp/salida 1

rustup target add wasm32-unknown-unknown
RUSTFLAGS="-C target-feature=+simd128" cargo build --profile web -p lince-wasm --target wasm32-unknown-unknown
```

`LINCE_HILOS=n` fija los hilos del adaptador.

## Cómo dibuja

- La página se traduce a una lista de dibujo y se pinta por bandas de filas, en paralelo. Si la lista pesa
  demasiado, se pinta lo que hay y se sigue.
- **Cobertura exacta** por píxel con cualquier regla de relleno y cualquier solape: cada fila se parte en
  franjas entre vértices y cruces. Las filas con muchísimas aristas (como las del ovillo) van por muestras,
  128 × 8 por píxel, con el número de vueltas exacto en cada una.
- **Rutas rápidas**: todas comprueban sus condiciones y, si no se cumplen, siguen por el camino normal.
  - Flate en paralelo: si no se reconocen los límites de bloque, sigue en secuencia.
  - Texto diminuto: un glifo que cabe en un píxel se pinta por su área, si nada lo recorta y no se monta con
    otro.
  - Mosaicos: con muchas celdas pequeñas, cada píxel sale de una tabla con la celda promediada en la huella
    del píxel. Las celdas de menos de un cuarto de píxel se sustituyen por su color medio.
  - Guiones de menos de 0,05 píxeles: se integran como la fracción pintada del trazo.
- Lo que la página usa y no se puede dibujar sale como aviso.

## Lo que falta

Grupos *knockout*, funciones de transferencia (`/TR`), CMaps predefinidos de chino, japonés y coreano y letras
de esos idiomas sin fuente incrustada, campos de formulario con valor pero sin apariencia, y BrotliDecode.

## Medidas

`bench/evolucion.html` guarda la historia entera, con las 16 sesiones de la arena. En el corpus de la arena:
conformidad 33/33, hostiles 26/26 y fuzzing 150/150.

Dentro de Paper Reader (Chrome, 1200 px, primera página de 1121 PDFs), el 22-12-2026: mediana de 6,3 ms frente a
7,2 de pdf.js 4.10.38; percentil 95, 80 frente a 72. Lince gana en 567 de los 1043 que dibujan los dos.

```sh
python bench/medir.py lince --iteracion "F11 · nombre"                  # las 16 sesiones de la arena
node bench/navegador.mjs SALIDA.json --carpeta DIR                      # en el lector
python bench/resumen_navegador.py SALIDA.json --iteracion "F11 · nombre" --commit SHA
python bench/grafica.py                                                 # rehace evolucion.html
```

## Dependencias

Ninguna. `miniz_oxide` se usa solo en los tests, para fabricar PDFs comprimidos. Prohibidas: hayro, pdf-rs,
lopdf, tiny-skia, vello y pdfium-render.

## Nombre

Crate `lince`, binario `lince-arena`. `lince` y `lynx` ya están ocupados en crates.io; no hace falta publicarlo
ahí, porque la arena instala con `cargo install --git`.
