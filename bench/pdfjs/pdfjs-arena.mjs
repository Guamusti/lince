// pdf.js 4.10.38 (el motor que usa hoy Paper Reader) con el protocolo de la arena
// (medir/adaptadores/comun.h), para comparar con Lince en las mismas condiciones.
// Basado en el adaptador de pdf.js de pdf-arena; en Node se dibuja con @napi-rs/canvas.
// Uso: node --max-old-space-size=16000 pdfjs-arena.mjs FICHERO LADO_PX PREFIJO PAGINA [PAGINA...]

import { getDocument, version } from 'pdfjs-dist/legacy/build/pdf.mjs';
import { createCanvas } from '@napi-rs/canvas';
import fs from 'fs';
import { pathToFileURL, fileURLToPath } from 'url';

const [fichero, ladoTxt, prefijo, ...paginas] = process.argv.slice(2);
const lado = +ladoTxt;
const ahora = () => performance.now() / 1000;
const evento = o => process.stdout.write(JSON.stringify(o) + '\n');
const fuentes = fileURLToPath(new URL('./node_modules/pdfjs-dist/standard_fonts/', import.meta.url));

evento({ paso: 'motor', nombre: 'pdf.js', version });

let t = ahora();
let doc;
try {
  doc = await getDocument({ url: pathToFileURL(fichero).href, disableFontFace: true, standardFontDataUrl: fuentes }).promise;
} catch (e) {
  evento({ paso: 'abrir', error: String(e?.message ?? e) });
  process.exit(1);
}
evento({ paso: 'abrir', s: ahora() - t, paginas: doc.numPages });

let fallos = 0;
for (const p of paginas.map(Number)) {
  if (p < 1 || p > doc.numPages) { evento({ paso: 'pagina', n: p, error: 'la página no existe' }); fallos++; continue; }
  t = ahora();
  try {
    const page = await doc.getPage(p);
    const v1 = page.getViewport({ scale: 1 });
    const viewport = page.getViewport({ scale: lado / Math.max(v1.width, v1.height) });
    const w = Math.max(1, Math.round(viewport.width)), h = Math.max(1, Math.round(viewport.height));
    const canvas = createCanvas(w, h);
    const context = canvas.getContext('2d');
    await page.render({ canvasContext: context, viewport }).promise;
    const rgba = context.getImageData(0, 0, w, h).data;
    evento({ paso: 'pagina', n: p, s: ahora() - t, pt: [v1.width, v1.height], px: [w, h] });
    const rgb = Buffer.alloc(w * h * 3);
    for (let i = 0, j = 0; i < rgba.length; i += 4, j += 3) {
      const a = rgba[i + 3] / 255;
      rgb[j] = rgba[i] * a + 255 * (1 - a); rgb[j + 1] = rgba[i + 1] * a + 255 * (1 - a); rgb[j + 2] = rgba[i + 2] * a + 255 * (1 - a);
    }
    fs.writeFileSync(`${prefijo}_p${p}.ppm`, Buffer.concat([Buffer.from(`P6\n${w} ${h}\n255\n`), rgb]));
    page.cleanup();
  } catch (e) {
    evento({ paso: 'pagina', n: p, error: String(e?.message ?? e) });
    fallos++;
  }
}
process.exit(fallos ? 1 : 0);
