# Brief: motor de PDF propio en Rust para competir en pdf-arena

> Contexto para la sesión de T3 Code. Léelo entero antes de escribir código.
> Autor del proyecto: Marcos (GitHub `Guamusti`). Idioma del código, los comentarios y la documentación: **español**.
> Nombre del motor: **Linze** (crate `linze`, binario `linze-arena`; repo actual `github.com/Guamusti/lince`, pendiente de renombrar).

## 1. Objetivo

Escribir desde cero un motor de PDF en Rust que:

1. **Entre en pdf-arena** (https://pdf-arena.com, repo `github.com/devruso-php-caca/pdf-arena`) y quede arriba en los tres ejes: velocidad y dibujo correcto en los "monstruos", estabilidad ante PDFs hostiles y conformidad con ISO 32000.
2. **Más adelante sustituya a pdf.js en Paper Reader** (`github.com/Guamusti/pdf-reader`, una PWA), compilado a WebAssembly. Por eso el núcleo no puede depender del sistema de ficheros ni de hilos del SO. Lee mediante un trait de E/S y paraleliza mediante un trait de ejecutor (ver §4).

No es un visor con interfaz. Es una librería más un binario adaptador para la arena.

## 2. El listón (ronda del 21-12-2026, semilla 186718383, Apple M1 Pro 32 GB)

- **11 motores ya pasan las 16 sesiones** (kret, BoquitaPDF, LaminaPDF, Anacleto, PDFinitivo, Centollo, Teseo, goPDF, Cota PDF, KriptaPDF, Parrocha). Seis son Rust propio: Centollo, Teseo, Galgo, PDFinitivo, Cota PDF y reader-core (este último sobre Hayro + Vello).
- Los mejores tiempos andan en décimas de segundo o pocos segundos por monstruo. Ejemplos: Teseo con enigma en 0,6 s y gigapixel en 1,8 s; KriptaPDF con abismo en 0,3 s.
- Los motores "de verdad" se quedan atrás: MuPDF 12/16, PDFium 7/16, pdf.js 5/16.
- **"Terminar" no es "dibujar bien".** La web compara miniaturas con respuestas de referencia (`medir/referencia.py`), usa testigos que dejan en N/A los dibujos que no son la página y aplica veredictos a mano. El mantenedor revisa cada PR línea a línea y documenta en `LECTORES.md` todo atajo, aproximación o copia que encuentra.

Conclusión: entrar es fácil, destacar no. La diferencia está en **dibujar exacto con rutas genéricas**, sin fallos de memoria y con mucha conformidad.

## 3. Reglas de la arena (incumplirlas significa PR rechazado)

- **Prohibido reconocer los ficheros.** Nada que mire la semilla, el nombre, la forma byte a byte de `generar.py` ni la "forma" de un monstruo. Cada ronda usa una semilla nueva y secreta, y la clase `Pluma` reescribe el mismo dibujo de formas equivalentes.
- **Regla de las rutas rápidas:** toda ruta especializada **comprueba sus condiciones** y, si no se cumplen, **vuelve al camino normal**. El camino normal tiene que saber dibujar lo mismo, solo que más despacio.
- **No copiar los modelos de `medir/referencia.py`** (el modelo de agujas `1-exp(-área)`, el umbral de 0,6 celdas de babel, los 4×4 muestreos, el muestreo de guiones en el centro del píxel). Varios motores lo hacen y queda anotado como mancha. Nuestro objetivo es dibujar exacto por geometría, no imitar la respuesta.
- Nada de red, procesos, `dlopen` ni JIT sin necesidad. Todos los hilos terminan antes de devolver la página.
- Licencia MIT. Dependencias, las mínimas y de crates.io (ver §4.3).

## 4. Arquitectura propuesta

### 4.1 Workspace

```
<nombre>/
  crates/
    sintaxis/    # lexer, objetos, xref clásica + xref stream, object streams, árbol de páginas
    filtros/     # Flate (+ predictores PNG/TIFF), LZW, ASCII85, ASCIIHex, RunLength, CCITT G4, DCT; más tarde JBIG2/JPX
    funciones/   # funciones tipo 0/2/3/4; el tipo 4 se compila a bytecode con evaluación por lotes SIMD
    raster/      # geometría f64, rasterizador de cobertura analítica, recortes, trazos, guiones, composición
    interp/      # intérprete de content streams, estado gráfico, Form XObjects, patrones, sombreados, imágenes, texto
    fuentes/     # Type3, TrueType (glyf), CFF/Type1C, Type1 (eexec), CID/Type0, CMaps; 14 estándar con fuentes libres
    motor/       # API pública: Documento::abrir(io) → paginas(), dibujar(n, lado_px) → RGBA
  arena/         # binario adaptador para pdf-arena (protocolo §5)
  wasm/          # (fase posterior) bindings wasm-bindgen para Paper Reader
  pruebas/       # PDFs mínimos propios, contraejemplos, comparación con MuPDF
  fuzz/          # cargo-fuzz sobre el parser y los filtros
```

### 4.2 Decisiones de diseño clave

- **E/S perezosa y con acceso aleatorio.** Trait `Fuente { fn leer_en(&self, off: u64, buf: &mut [u8]) }`: `pread`/`mmap` en nativo y `Blob.slice` en WASM. Nunca cargar el fichero entero, porque el gigapixel pesa 2,5 GB y comprimido sigue siendo enorme.
- **Nada de recursión sin tope.** El árbol de páginas tiene 1.000.000 de niveles: se recorre de forma iterativa, con un índice de páginas construido una vez y herencia de `/MediaBox`, `/Rotate` y `/Resources` resuelta sin pila. Igual para Forms anidados y patrones: pila explícita y tope de profundidad.
- **Geometría en f64** de punta a punta hasta la rejilla de píxeles. El abismo baja con zoom hasta celdas de ~0,1 mm en una página de 381 km (`/UserUnit 75000`), y f32 ya no sirve ahí.
- **Rasterizador propio de cobertura analítica exacta** (área por celda, estilo font-rs/stb_truetype generalizado), con reglas no nula y par-impar, filas dispersas y aristas cubetadas por fila (CSR). Tiene que aguantar paths de millones de aristas (el ovillo tiene 1.000.002) sin muestreo ni modelos estadísticos.
- **Culling y nivel de detalle por tamaño proyectado:** si un Form, una celda de patrón o un glifo proyecta menos de un píxel, se integra su contribución en vez de recorrerlo entero. Tiene que ser **exacto o con cota de error demostrada**, no una heurística que "da parecido".
- **Imágenes en streaming con submuestreo directo** al tamaño de salida (filtro de caja en área): decodificar fila a fila y acumular, sin materializar nunca los 6 GB del gigapixel. Contadores en u64, porque la imagen tiene más de 2^31 píxeles.
- **Funciones tipo 4:** compilar el PostScript a bytecode (registros, no pila), con plegado de constantes y evaluación por lotes de píxeles (SIMD portable, por ejemplo el crate `wide`). Detección de ciclos con Brent **por igualdad exacta de bits**, que es exacta y genérica. Nunca Mariani-Silver ni rellenar bloques por su borde: el firmamento está hecho para cazar eso.
- **Recortes:** representados como conjunto de intervalos por subfila o como máscara de cobertura acotada, nunca una máscara por recorte. La cebolla encadena 100.000 recortes sin `q`/`Q`.
- **Paralelismo:** franjas de filas en paralelo con `std::thread::scope` detrás de un trait `Ejecutor` (en WASM, secuencial o con Web Workers más adelante).
- **Errores, nunca pánicos:** `Result` en todo el camino, `try_reserve` para reservas grandes y topes configurables (memoria, operadores, profundidad, tamaño de imagen). Un PDF hostil devuelve error limpio en el JSON.

### 4.3 Dependencias

Por defecto, **ninguna en el núcleo**. Las que se acepten se aprueban caso a caso y quedan apuntadas en el README con su motivo. Candidatas razonables para no bloquearse al principio, sustituibles después: `miniz_oxide` o `zlib-rs` (Flate) y `wide` (SIMD). **No** usar hayro, pdf-rs, lopdf, tiny-skia, vello ni pdfium-render: queremos un motor propio.

## 5. Protocolo del adaptador (contrato exacto, `medir/adaptadores/comun.h`)

```
<nombre>-arena FICHERO.pdf LADO_PX PREFIJO PAGINA [PAGINA...]
```

- Abre el PDF **una vez** y dibuja cada página pedida con el **lado mayor a LADO_PX** (1000 en la arena) en `PREFIJO_pN.ppm` (P6, RGB, fondo blanco compuesto).
- Por stdout, **una línea JSON por paso, con flush en cuanto termina** (el orquestador corta a los 300 s o a los 24 GB y se queda con lo que haya llegado):

```
{"paso":"motor","nombre":"<Nombre>","version":"0.1.0"}
{"paso":"abrir","s":0.003,"paginas":1000000}
{"paso":"pagina","n":1,"s":3.31,"pt":[612,792],"px":[773,1000]}
{"paso":"pagina","n":1025,"error":"la página no existe"}
```

- `s` es tiempo de reloj del paso. **Escribir el PPM queda fuera** de la medición.
- `pt` es el tamaño con `/Rotate` y `/UserUnit` aplicados. `px` se calcula como `encajar()` en `comun.h` (redondeo `+0.5`, mínimo 1).
- Código de salida distinto de 0 si alguna página falló.
- Entrega en la arena: un `medir/contrincantes/<nombre>.json` con `"comando": "estandar"`, una receta en `compilar()` de `medir/arena.py` (`cargo install --git github.com/Guamusti/<nombre> --rev <commit> --locked --bin <nombre>-arena`, copiado a `lectores/bin/<nombre>`) y un párrafo en `TEXTO_LECTORES`. Mirar como modelo las entradas de **Teseo** y **Galgo**, que son Rust sin carpeta en `adaptadores/`.

## 6. Los monstruos y la estrategia genérica para cada uno

Sesiones medidas: la portada de cada uno más `infinito` en una página aleatoria y en la 999.999, y `babel` página 2 (zoom). 16 en total.

| Monstruo | Qué castiga | Estrategia genérica |
|---|---|---|
| fractal | 11 niveles de Forms, 29.000 M curvas, 12 M grupos de transparencia, fusión, máscaras suaves, sombreado tipo 4 por píxel | Caché de Forms por (objeto, CTM proyectada, estado relevante); culling por tamaño proyectado; grupos pequeños compuestos de forma analítica |
| gigapixel | Imagen RGB de 46.341² px (más de 2^31) con margen y piezas lisas encima | Inflate en streaming más submuestreo por área directo a la rejilla de salida; contadores u64; leer de verdad el contenido de la página (`cm`, recortes, piezas) |
| abismo | Página de 381 km, quadtree con 1,4 M de manzanas en un path, Bézier rectas (`v`,`y`), guiones | f64; aplanado de curvas con tolerancia en píxeles; rasterizador exacto; guiones con fase correcta |
| malla | 36 M triángulos Gouraud plegados; uno es máscara de luminancia del otro | Rasterizado de triángulos con cobertura y baricéntricas en f64; máscara de luminancia a resolución de salida |
| infinito | 1 M páginas, árbol de 1 M niveles, object streams al azar, herencia lejana | Índice de páginas iterativo; object streams decodificadas bajo demanda y cacheadas; herencia sin recursión |
| babel | 42 niveles de patrones de mosaico (10^84 celdas), cuadro con agujero (par-impar) y piezas encima; pág. 2 = zoom 10^20 | Expandir patrones solo mientras la celda proyecte más de un umbral; por debajo, color medio **exacto** calculado recursivamente con memoización por patrón; respetar el path y su regla de relleno |
| oraculo | Mandelbrot en función tipo 4 de más de 410.000 operadores, por píxel | Compilador de tipo 4 más evaluación SIMD por lotes y multihilo; Brent por bits |
| firmamento | Igual, con trampas de 1-2 px tras 400 iteraciones | Evaluar cada píxel, sin rellenar bloques por su borde |
| enigma | 100.000 rondas Feistel por píxel, enteros < 2^24 | El mismo compilador: análisis de rangos que demuestre que los enteros caben y operar en u32/i32 SIMD, exacto |
| guiones | 999 líneas con guiones de 10^-6 pt (10^13 guiones) | Guiones más pequeños que un píxel integrados de forma analítica como cobertura media **exacta** por píxel (no muestreo en el centro) |
| ovillo | Un path con 1.000.002 aristas que se cruzan | Rasterizador de winding continuo exacto, O(aristas + píxeles), sin modelo de agujas |
| cebolla | 100.000 recortes circulares encadenados, rellenos de página entera | Recorte como intervalos por subfila (intersección incremental); el relleno solo cae en lo que queda |
| helipuerto | ~22,5 M trazos de longitud cero con remate redondo (plano real de AutoCAD) | Pintar el trazo nulo con remate redondo (disco) es obligatorio; ruta rápida para discos sub-píxel con área exacta |

## 7. Estabilidad y conformidad

- **Estabilidad** (`hostil.py` más `medir/estabilidad.py`): 26 casos malformados (xref en bucle, `/Length` falsos, `/Index` que desborda, bombas de descompresión, CMap de 4 M llaves, `funcion_enorme`, `guion_q`, `contenidos_miles`, `nombre_hex`…) más 150 mutaciones de fuzzing. Se premia "aguanta": error limpio o dibujo, sin señal, cuelgue ni explosión de memoria. Pasar el corpus en CI y usar `cargo fuzz` desde el primer parser.
- **Conformidad** (`conforme.py` más `medir/conformidad.py`): 33 PDFs mínimos, cada uno de un color liso conocido. Filtros (ASCIIHex, ASCII85, RunLength, LZW, Flate con predictor, CCITT G4, DCT), color (Separation, DeviceN, Indexed, Lab), sombreados 1-7 y PatternType 2, transparencia (alfa, modos de fusión, máscaras suaves), fuentes (Type3, TrueType, Type0/CID, CFF, Type1), OCG, imagen en línea, Form, patrón de teselado. Objetivo: **33/33**.

## 8. Hoja de ruta

1. **Esqueleto (día 1):** workspace, lexer y parser, xref clásica, página simple con `re f` en RGB, adaptador con el protocolo §5. Medir `guiones` y `helipuerto`.
2. **Sintaxis completa:** xref streams, object streams, árbol de páginas iterativo de 1 M niveles, herencia. Objetivo: las tres sesiones de `infinito` en menos de 1 s.
3. **Rasterizador exacto:** relleno no nulo/par-impar, curvas, trazos (uniones, remates, inglete), guiones analíticos, recortes por intervalos. Objetivo: `ovillo`, `abismo`, `cebolla`, `guiones` y `helipuerto` correctos.
4. **Funciones y sombreados:** compilador tipo 4 más SIMD, tipos 0/2/3, sombreados 1-7, mallas. Objetivo: `oraculo`, `firmamento`, `enigma` y `malla`.
5. **Imágenes y transparencia:** Flate en streaming, submuestreo por área, DCT, grupos, fusión, máscaras suaves. Objetivo: `gigapixel` y `fractal`.
6. **Patrones:** teselado recursivo con color medio exacto. Objetivo: `babel` (las dos páginas).
7. **Conformidad:** fuentes (Type3, TrueType, CFF, Type1, CID), filtros que falten, espacios de color, OCG. Objetivo: 33/33.
8. **Estabilidad:** corpus hostil más fuzzing en CI y revisión de todos los topes.
9. **PR a la arena** con etiqueta fijada.
10. **(Después) WASM para Paper Reader:** sustituir `pdf-engine.js` (pdf.js 4.10.38) por el motor, manteniendo capa de texto, búsqueda y enlaces (requieren extracción de texto y anotaciones, no incluidas en las fases 1-9).

## 9. Bucle de desarrollo

```sh
git clone https://github.com/devruso-php-caca/pdf-arena   # al lado del motor, nunca dentro
cd pdf-arena
python3 generar.py todos                                  # ~3 GB en ./out, semilla al azar (cambiarla a menudo)
python3 generar.py babel --semilla 123 --out /tmp/p       # uno solo; ver --help para versiones pequeñas
python3 medir/referencia.py --help                        # respuestas correctas sin lector (solo para COMPARAR)
python3 hostil.py todos && python3 conforme.py todos
```

- Instalar el binario en `pdf-arena/lectores/bin/<nombre>`, crear la ficha y ejecutar `python3 medir/arena.py medir --lectores <nombre>`. `python3 medir/arena.py hoja` genera las miniaturas para revisar a ojo.
- Probar **siempre con varias semillas**. Si el dibujo cambia entre semillas, hay un bug o un atajo.
- Comparar con MuPDF (`mutool draw`) en los PDFs pequeños y en los contraejemplos propios de `pruebas/`.
- Por cada ruta rápida, un test con un PDF mínimo que **no** cumpla sus condiciones y verifique que el camino normal dibuja lo mismo.
- `cargo clippy -- -D warnings`, `cargo test`, y benchmarks con `--release`, `lto = "fat"`, `codegen-units = 1` y `-C target-cpu=native` solo en el binario de la arena.
- La arena mide en ARM64 (M1 Pro): el SIMD tiene que ir bien en NEON y no solo en AVX2.

## 10. Material de referencia en el repo de la arena

- `CLAUDE.md`: historia del proyecto y decisiones del mantenedor (nunca rebajar la dificultad, todo PDF válido, regla de rutas rápidas, testigos).
- `LECTORES.md`: revisión detallada de cada motor, con sus atajos, fallos y aproximaciones. **Leer las entradas de Teseo, Centollo 1.0.0 y Galgo** para ver qué se considera aceptable y qué se anota como mancha.
- `medir/adaptadores/comun.h`: protocolo. `medir/arena.py`: `comando()`, `compilar()`, `SESIONES`, testigos.
- `generar.py`: cómo se construye cada monstruo (para entenderlo, **no** para reconocerlo).
