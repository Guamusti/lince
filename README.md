# Lince

Motor de PDF propio en Rust, sin dependencias. Compite en [pdf-arena](https://pdf-arena.com) y, compilado a
WebAssembly, dibuja las páginas en Paper Reader. El contexto completo está en [`AGENTS.md`](AGENTS.md).

Código bajo licencia MIT. Los recursos de terceros conservan sus propias licencias en
[`crates/fuentes/datos`](crates/fuentes/datos). Las fuentes Foxit proceden de PDFium (BSD),
Liberation Sans y BIZ UDGothic se distribuyen bajo la OFL 1.1 y el mapa UniJIS-UTF16-H incluye
el aviso de Adobe. La sustituta japonesa se incluye solo en nativo para limitar la descarga web.
El intérprete de instrucciones TrueType admite un subconjunto para colocar los trazos de glifos
compuestos. Si el programa excede el presupuesto o usa instrucciones incompatibles, conserva
el contorno original.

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

Todo es Rust seguro salvo dos sitios: la interfaz C de `wasm/` y `crates/lince/src/hilos.rs`, el equipo de hilos que
se reaprovecha durante una página (ampliar la vida de una referencia, explicado allí). Los hilos terminan antes de
devolver la página.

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
  - Un formulario con mucho dibujo que se repite en otra página se guarda ya traducido, y solo vale si el sitio, el
    estado, las capas y los recursos son los mismos.
  - Un contenido enorme se descomprime, se interpreta en trozos y se pinta a la vez; si un trozo depende de algo que no
    sabe, se sigue en secuencia desde ahí, sobre lo ya pintado.
  - Una máscara suave sencilla se pinta directamente como factores, por bandas, sin guardar su grupo entero.
  - Recortes convexos: si las cuerdas de sus bordes demuestran que no quitan nada de una banda, no se tocan sus puntos.
    Un relleno opaco que lo tapa todo se apunta como color, y solo se escribe si hace falta.
  - Mallas: del último triángulo al primero, saltando los grupos cuyas losas ya están llenas.
  - Sombreados axiales y radiales: una tabla de 1024 tramos, solo donde se ha comprobado que interpolar no se aparta más
    de un cuarto de nivel de 8 bits; en los demás tramos se evalúa la función.
- **Más fino donde hace falta** (`dibujar`, no `dibujar_ventana`): la cobertura exacta de cada pintura no basta
  cuando se componen varias que comparten bordes. Los grupos con modos de fusión y las páginas con polígonos que
  comparten lados se componen con 4 × 4 píxeles por cada uno de la página, y luego se promedian.
- Las curvas aplanadas conservan su área, y los ingletes entre curvas salen de sus tangentes.
- Lo que la página usa y no se puede dibujar sale como aviso.

## Lo que falta

Funciones de transferencia (`/TR`), CMaps predefinidos de chino, japonés y coreano y letras
de esos idiomas sin fuente incrustada, campos de formulario con valor pero sin apariencia, y BrotliDecode.

## Medidas

`bench/evolucion.html` guarda la historia entera, con las 16 sesiones de la arena. En el corpus de la arena:
conformidad 56/56, hostiles 29/29 y fuzzing 150/150.

Las 16 sesiones suman 4,5 s en un i5-14600KF con 20 hilos (5,4 s en F13 y 7,2 s antes).

Dentro de Paper Reader (Chrome, 1200 px, primera página de 1133 PDFs), el 23-12-2026: mediana de 5,1 ms frente a
6,7 de pdf.js 4.10.38; percentil 95, 76 frente a 69. Lince gana en 686 de los 1046 que dibujan los dos.

```sh
python bench/arena.py                                                   # notas como las de la web, con las referencias
python bench/duelo.py lince=target/release/lince-arena teseo=RUTA         # contra otro motor, en el mismo equipo
gh workflow run mac.yml                                                 # lo mismo en un Mac de GitHub
python bench/medir.py lince --iteracion "F14 · nombre"                  # las 16 sesiones de la arena
node bench/navegador.mjs SALIDA.json --carpeta DIR                      # en el lector
python bench/resumen_navegador.py SALIDA.json --iteracion "F14 · nombre" --commit SHA
python bench/grafica.py                                                 # rehace evolucion.html
```

## Dependencias

Ninguna. `miniz_oxide` se usa solo en los tests, para fabricar PDFs comprimidos. Prohibidas: hayro, pdf-rs,
lopdf, tiny-skia, vello y pdfium-render.

## Nombre

Crate `lince`, binario `lince-arena`. `lince` y `lynx` ya están ocupados en crates.io; no hace falta publicarlo
ahí, porque la arena instala con `cargo install --git`.
