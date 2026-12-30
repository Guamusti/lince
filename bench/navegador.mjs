// Linze y pdf.js dentro de Paper Reader, en un Chrome de verdad: tiempo hasta tener la página en el
// lienzo y diferencia media entre los dos dibujos.
//   node bench/navegador.mjs SALIDA.json [--lado 1200] [--movil] [--capturas DIR] FICHERO.pdf[:PAG]...
//   node bench/navegador.mjs SALIDA.json --carpeta DIR
import { createRequire } from "node:module";
import { readdirSync, readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { basename, join } from "node:path";

const LECTOR = fileURLToPath(new URL("../../pdf-reader/", import.meta.url));
const NM = join(LECTOR, "tests/e2e/node_modules");
const { chromium, devices } = createRequire(join(LECTOR, "tests/e2e/package.json"))("@playwright/test");

const args = process.argv.slice(2);
const opcion = (n, d) => { const i = args.indexOf(n); return i < 0 ? d : args.splice(i, 2)[1]; };
const lado = Number(opcion("--lado", 1200));
const capturas = opcion("--capturas", "");
const carpeta = opcion("--carpeta", "");
const wasm = opcion("--wasm", "");
const movil = args.includes("--movil") && args.splice(args.indexOf("--movil"), 1).length > 0;
const salida = args.shift();
const lista = carpeta ? readdirSync(carpeta).filter((f) => f.endsWith(".pdf")).map((f) => join(carpeta, f)) : args;
const trabajos = lista.map((x) => { const m = /^(.*\.pdf)(?::(\d+))?$/.exec(x); return { ruta: m[1], pagina: Number(m[2] || 1) }; });
if (capturas) mkdirSync(capturas, { recursive: true });

const tipos = { js: "text/javascript", mjs: "text/javascript", wasm: "application/wasm" };
let navegador;
async function nueva() {
  // Una pestaña bloqueada no se deja cerrar: se cambia de navegador entero, sin esperar al viejo.
  navegador?.close().catch(() => {});
  navegador = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH || undefined });
  const contexto = await navegador.newContext({ ...(movil ? devices["iPhone 13"] : {}), serviceWorkers: "block" });
  await contexto.route("**/*", (ruta, peticion) => {
    const url = new URL(peticion.url());
    const dar = (f) => { try { return ruta.fulfill({ body: readFileSync(f), contentType: tipos[f.split(".").pop()] || "application/octet-stream" }); } catch { return ruta.fulfill({ status: 404 }); } };
    if (url.host === "banco.test") {
      if (url.pathname === "/") return ruta.fulfill({ contentType: "text/html", body: "<!doctype html>" });
      if (url.pathname.startsWith("/pdf/")) return dar(trabajos[Number(url.pathname.slice(5))].ruta);
      if (wasm && (url.pathname === "/linze.wasm" || url.pathname === "/lince.wasm")) return dar(wasm);
      return dar(join(LECTOR, url.pathname));
    }
    if (url.host.startsWith("cdnjs")) return dar(join(NM, "pdfjs-dist/build", basename(url.pathname)));
    if (url.pathname.includes("pdfjs-dist@")) return dar(join(NM, "pdfjs-dist", url.pathname.split(/pdfjs-dist@[^/]+/)[1]));
    return ruta.abort();
  });
  const p = await contexto.newPage();
  await p.goto("https://banco.test/");
  await p.evaluate(async () => {
    window.motor = await import("/pdf-engine.js?v=7");
    window.dibujar = async (blob, pagina, lado, modo) => {
      localStorage.setItem("paper-motor", modo);
      const t0 = performance.now();
      const doc = await motor.openPdfBlob(blob);
      try {
        const page = await doc.getPage(pagina);
        const uno = page.getViewport({ scale: 1 });
        const viewport = page.getViewport({ scale: lado / Math.max(uno.width, uno.height) });
        const lienzo = Object.assign(document.createElement("canvas"), { width: Math.max(1, Math.round(viewport.width)), height: Math.max(1, Math.round(viewport.height)) });
        const canvasContext = lienzo.getContext("2d", { willReadFrequently: false });
        const t1 = performance.now();
        await page.render({ canvasContext, viewport }).promise;
        const datos = canvasContext.getImageData(0, 0, lienzo.width, lienzo.height).data;
        const t2 = performance.now();
        const propio = doc.linze || doc.lince;
        return { datos, lienzo, abrir: t1 - t0, ms: t2 - t1, respaldo: propio?.respaldos[0] || null, linze: propio?.dibujadas || 0 };
      } finally {
        await doc.destroy();
      }
    };
  });
  return p;
}
let pagina = await nueva();
// Una pasada en frío para que los dos motores estén ya cargados.
const medir = (i, frio) => pagina.evaluate(async ({ i, n, lado, foto }) => {
  const blob = await (await fetch(`/pdf/${i}`)).blob();
  const r = {}, dibujos = {};
  for (const m of ["pdfjs", "linze"]) {
    try {
      // La mejor de dos: la primera carga también las tablas de cada motor.
      const a = await window.dibujar(blob, n, lado, m);
      const b = a.ms < 2000 ? await window.dibujar(blob, n, lado, m) : a;
      dibujos[m] = b;
      r[m] = { ms: Math.min(a.ms, b.ms), respaldo: b.respaldo, propia: b.linze > 0 };
    } catch (e) { r[m] = { error: String(e?.message || e) }; }
  }
  const { pdfjs: a, linze: b } = dibujos;
  if (a && b && a.datos.length === b.datos.length) {
    let suma = 0;
    for (let k = 0; k < a.datos.length; k++) suma += Math.abs(a.datos[k] - b.datos[k]);
    r.diferencia = suma / (a.datos.length * 0.75);
  }
  if (foto) r.fotos = [a, b].map((x) => x?.lienzo.toDataURL("image/png"));
  return r;
}, { i, n: trabajos[i].pagina, lado, foto: !!capturas && !frio });
await medir(0, true).catch(() => {});

const res = [];
for (let i = 0; i < trabajos.length; i++) {
  const nombre = `${basename(trabajos[i].ruta, ".pdf")}:${trabajos[i].pagina}`;
  let reloj;
  const tope = new Promise((_, mal) => { reloj = setTimeout(() => mal(new Error("más de 40 s")), 40000); });
  let r;
  try { r = await Promise.race([medir(i), tope]); } catch (e) {
    r = { error: String(e.message).split("\n")[0] };
    console.log(nombre, r.error);
    pagina = await nueva();
  }
  clearTimeout(reloj);
  if (r.fotos) { r.fotos.forEach((f, k) => f && writeFileSync(join(capturas, `${nombre.replace(":", "_")}_${k ? "linze" : "pdfjs"}.png`), Buffer.from(f.split(",")[1], "base64"))); delete r.fotos; }
  res.push({ nombre, ...r });
  if (i % 25 === 24) writeFileSync(salida, JSON.stringify(res));
  if (trabajos.length < 40) console.log(nombre, JSON.stringify(r));
}
writeFileSync(salida, JSON.stringify(res));
const bien = res.filter((r) => r.linze?.propia && r.pdfjs?.ms);
const med = (v) => v.sort((a, b) => a - b)[v.length >> 1];
const cuantil = (v, q) => v.sort((a, b) => a - b)[Math.floor(v.length * q)];
console.log(JSON.stringify({
  total: res.length, linze: bien.length, respaldo: res.filter((r) => r.linze?.respaldo).length, sin_resultado: res.filter((r) => r.error).length,
  mediana_ms: [med(bien.map((r) => r.pdfjs.ms)), med(bien.map((r) => r.linze.ms))],
  p95_ms: [cuantil(bien.map((r) => r.pdfjs.ms), .95), cuantil(bien.map((r) => r.linze.ms), .95)],
  suma_ms: [bien.reduce((s, r) => s + r.pdfjs.ms, 0), bien.reduce((s, r) => s + r.linze.ms, 0)],
  mas_rapido: bien.filter((r) => r.linze.ms < r.pdfjs.ms).length, diferencia_mediana: med(bien.map((r) => r.diferencia ?? 0)),
}));
process.exit(0);
