# Lince

Motor de PDF propio en Rust. Primero para competir en [pdf-arena](https://pdf-arena.com) y,
después, para sustituir a pdf.js en Paper Reader compilado a WebAssembly. El contexto completo
está en [`AGENTS.md`](AGENTS.md).

Licencia MIT.

## Estructura

```
crates/
  sintaxis/   lexer, objetos, parser, xref clásica, streams y árbol de páginas
  filtros/    filtros de stream en streaming (FlateDecode)
  funciones/  (fase 4) funciones tipo 0/2/3/4
  raster/     geometría f64 y rasterizador de cobertura por área
  interp/     intérprete de content streams
  fuentes/    (fase 7) fuentes
  lince/      API pública: Documento::abrir(fuente) → paginas(), dibujar(n, lado)
arena/        binario lince-arena para pdf-arena (protocolo de medir/adaptadores/comun.h)
pruebas/      PDFs mínimos propios y contraejemplos
```

El núcleo no toca el sistema de ficheros: lee mediante el trait `Fuente` (lecturas
posicionales). Solo `arena/` abre ficheros.

## Compilar y probar

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
RUSTFLAGS="-C target-cpu=native" cargo build --release -p lince-arena   # solo para medir
target/release/lince-arena FICHERO.pdf 1000 /tmp/salida 1
```

El perfil `release` ya lleva `lto = "fat"` y `codegen-units = 1`. `target-cpu=native` va
por `RUSTFLAGS` porque Cargo no lo admite por binario.

## Estado (fase 1 de la hoja de ruta, §8 de AGENTS.md)

Hecho:

- Lexer en streaming (los tokens pueden partirse entre trozos de búfer) y parser iterativo con
  tope de anidamiento.
- Xref clásica con cadena `/Prev` y detección de bucles; `/Length` dudoso → búsqueda de
  `endstream`.
- Árbol de páginas iterativo con herencia de `MediaBox`, `CropBox`, `Rotate` y `Resources`.
- FlateDecode en streaming. Varios content streams por página, unidos.
- Intérprete: `q Q cm`, `m l c v y h re`, `f F f* B B* b b*` (la parte de relleno),
  `g G rg RG k K cs CS sc scn SC SCN` en gris, RGB y CMYK de dispositivo.
- Rasterizador de área exacta por celda para segmentos rectos, no nulo y par-impar.
- Adaptador `lince-arena` con el protocolo exacto.

Pendiente (se lee bien, se salta y sale como aviso en stderr): trazos y guiones, recortes
(fase 3), sombreados (4), imágenes, ExtGState y transparencia (5), patrones (6), texto y
espacios de color con nombre (7). Tampoco hay aún xref streams ni object streams (fase 2).

Limitación conocida del rasterizador: con subpaths que se solapan dentro de un mismo píxel la
cobertura es aproximada (suma de áreas con signo). La fase 3 lo sustituye por winding exacto.

### Primera medida (21-12-2026, semilla 255551909, Windows x86-64)

| PDF | abrir | página 1 | dibujo |
|---|---|---|---|
| guiones | 0,0003 s | 0,009 s | en blanco: todo son trazos (fase 3) |
| helipuerto | 0,0003 s | 8,4 s | en blanco: todo son trazos (fase 3) |

Los 8,4 s del helipuerto son solo leer sus 709 MB de contenido (22,5 M trazos): el lexer va
byte a byte y es lo primero que hay que acelerar.

## Dependencias

| Crate | Dónde | Por qué |
|---|---|---|
| `miniz_oxide` | `filtros` | Inflate de FlateDecode en streaming, en Rust puro y sin `unsafe` en nuestra parte. Sustituible por un inflate propio más adelante. |

Prohibidas: hayro, pdf-rs, lopdf, tiny-skia, vello y pdfium-render.

## Nombre

Crate `lince`, binario `lince-arena`. `lince` y `lynx` ya están ocupados en crates.io; no hace
falta publicarlo ahí, porque la arena instala con `cargo install --git`.
