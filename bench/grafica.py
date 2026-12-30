"""
Genera bench/evolucion.html a partir de bench/historial.json: la evolución de Linze, iteración a
iteración, frente a pdf.js 4.10.38 (el motor que usa hoy Paper Reader). Un único HTML que se
regenera entero cada vez, así guarda toda la historia.

    python bench/grafica.py
"""
import json, os, sys

AQUI = os.path.dirname(os.path.abspath(__file__))


def main():
    with open(os.path.join(AQUI, "historial.json"), encoding="utf8") as f:
        hist = json.load(f)
    nav = []
    if os.path.exists(os.path.join(AQUI, "historial_navegador.json")):
        with open(os.path.join(AQUI, "historial_navegador.json"), encoding="utf8") as f:
            nav = json.load(f)
    reales = []
    if os.path.exists(os.path.join(AQUI, "historial_reales.json")):
        with open(os.path.join(AQUI, "historial_reales.json"), encoding="utf8") as f:
            reales = json.load(f)
    incrustar = lambda x: json.dumps(x, ensure_ascii=False).replace("</", "<\\/")
    html = PLANTILLA.replace("__DATOS__", incrustar(hist)).replace("__NAVEGADOR__", incrustar(nav)) \
        .replace("__REALES__", incrustar(reales))
    sal = os.path.join(AQUI, "evolucion.html")
    with open(sal, "w", encoding="utf8") as f:
        f.write(html)
    print(f"escrito {sal}")


PLANTILLA = r"""<!doctype html>
<html lang="es">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Evolución de Linze</title>
<style>
:root {
  color-scheme: light;
  --plano: #f9f9f9; --superficie: #ffffff;
  --tinta-1: #191919; --tinta-2: #666666;
  --rejilla: #e7e7e7; --eje: #c2c2c2; --borde: rgba(11,11,11,0.10);
  --linze: #257de0; --linze1: #7cb3f5; --mejor: #d97706; --ref: #8c8c8c;
}
@media (prefers-color-scheme: dark) {
  :root:not([data-theme="light"]) {
    color-scheme: dark;
    --plano: #0b0b0b; --superficie: #191919;
    --tinta-1: #efefef; --tinta-2: #9c9c9c;
    --rejilla: #303030; --eje: #474747; --borde: rgba(255,255,255,0.10);
    --linze: #338ced; --linze1: #63a4f5; --mejor: #f59e0b; --ref: #7d7d7d;
  }
}
:root[data-theme="dark"] {
  color-scheme: dark;
  --plano: #0b0b0b; --superficie: #191919;
  --tinta-1: #efefef; --tinta-2: #9c9c9c;
  --rejilla: #303030; --eje: #474747; --borde: rgba(255,255,255,0.10);
  --linze: #338ced; --linze1: #63a4f5; --mejor: #f59e0b; --ref: #7d7d7d;
}
* { box-sizing: border-box; }
body { margin: 0; background: var(--plano); color: var(--tinta-1);
  font: 15px/1.45 system-ui, -apple-system, "Segoe UI", sans-serif; }
main { max-width: 1120px; margin: 0 auto; padding: 24px 16px 48px; }
h1 { font-size: 24px; margin: 0 0 6px; font-weight: 650; }
h2 { font-size: 17px; margin: 32px 0 4px; font-weight: 620; }
.sub { color: var(--tinta-2); margin: 0 0 4px; max-width: 70ch; }
.rejilla { display: grid; grid-template-columns: 1fr; gap: 16px; margin-top: 12px; }
@media (min-width: 760px) { .rejilla { grid-template-columns: 1fr 1fr; } }
.tarjeta { background: var(--superficie); border: 1px solid var(--borde); border-radius: 12px;
  padding: 14px 14px 10px; position: relative; min-width: 0; }
.tarjeta h3 { font-size: 14.5px; margin: 0; font-weight: 620; }
.tarjeta .eje-y { color: var(--tinta-2); font-size: 12.5px; margin: 2px 0 6px; }
.nota { color: var(--tinta-2); font-size: 12.5px; margin: 6px 0 0; }
svg { display: block; width: 100%; height: auto; overflow: visible; }
svg text { font-family: inherit; fill: var(--tinta-2); font-size: 11.5px; font-variant-numeric: tabular-nums; }
svg text.fuerte { fill: var(--tinta-1); font-weight: 600; stroke: var(--superficie); stroke-width: 4px;
  stroke-linejoin: round; paint-order: stroke; }
ol.iter { margin: 8px 0 0; padding-left: 20px; color: var(--tinta-2); font-size: 13.5px; }
ol.iter b { color: var(--tinta-1); font-weight: 600; }
code { font-family: ui-monospace, "Cascadia Mono", Consolas, monospace; font-size: 12.5px; }
.tooltip { position: absolute; pointer-events: none; background: var(--superficie); color: var(--tinta-1);
  border: 1px solid var(--borde); border-radius: 8px; padding: 8px 10px; font-size: 12.5px;
  box-shadow: 0 4px 16px rgba(0,0,0,0.12); min-width: 190px; display: none; z-index: 2; }
.tooltip .t { color: var(--tinta-2); margin-bottom: 4px; }
.tooltip .fila { display: flex; align-items: center; gap: 6px; margin: 2px 0; }
.tooltip .fila b { font-variant-numeric: tabular-nums; }
.tooltip .clave { width: 12px; height: 0; border-top: 2px solid; flex: none; }
.tooltip .det { color: var(--tinta-2); font-size: 11.5px; margin-left: 18px; }
details { margin-top: 28px; }
summary { cursor: pointer; font-weight: 600; }
table { border-collapse: collapse; width: 100%; font-size: 12.5px; margin-top: 10px;
  font-variant-numeric: tabular-nums; }
.tabla { overflow-x: auto; background: var(--superficie); border: 1px solid var(--borde); border-radius: 12px; margin-top: 10px; }
th, td { text-align: left; padding: 6px 10px; border-bottom: 1px solid var(--rejilla); white-space: nowrap; }
th { color: var(--tinta-2); font-weight: 600; }
td.n { text-align: right; }
.tema { position: absolute; top: 24px; right: 16px; background: var(--superficie); color: var(--tinta-1);
  border: 1px solid var(--borde); border-radius: 8px; padding: 4px 10px; font: inherit; font-size: 13px; cursor: pointer; }
header { position: relative; padding-right: 90px; }
.leyenda { display: flex; flex-wrap: wrap; gap: 14px; margin: 10px 0 0; font-size: 13px; color: var(--tinta-2); }
.leyenda span { display: inline-flex; align-items: center; gap: 6px; }
.muestra { width: 16px; height: 0; border-top: 2.5px solid; display: inline-block; }
.muestra.disc { border-top-style: dashed; }
.punto { width: 8px; height: 8px; border-radius: 50%; display: inline-block; margin-right: 7px; vertical-align: middle; }
</style>
</head>
<body>
<main>
<header>
  <h1>Linze frente a pdf.js y el mejor motor actual</h1>
  <p class="sub" id="sub"></p>
  <div class="leyenda" id="leyenda"></div>
  <button class="tema" id="tema" type="button">Tema</button>
</header>

<ol class="iter" id="iteraciones"></ol>

<section id="reales" hidden>
<h2>Uso diario: PDFs reales de la web</h2>
<p class="sub" id="realessub"></p>
<div class="leyenda">
  <span><i class="muestra" style="border-color:var(--linze)"></i>Linze (todos los hilos)</span>
  <span><i class="muestra disc" style="border-color:var(--linze1)"></i>Linze (un hilo)</span>
  <span><i class="muestra" style="border-color:var(--mejor)"></i>PDFium (mejor motor actual)</span>
  <span><i class="muestra" style="border-color:var(--ref)"></i>MuPDF</span>
</div>
<div class="rejilla" id="realesgraf"></div>
<div class="tabla"><table id="tablareales"></table></div>
<p class="nota" id="realesnota"></p>
</section>

<h2>En el lector: el corpus de pruebas de pdf.js en Chrome</h2>
<p class="sub" id="navsub"></p>
<div class="rejilla" id="navegador"></div>

<h2>Tiempo por sesión de la arena</h2>
<p class="sub">Abrir el PDF y dibujar la página con el lado mayor a 1000 px, en un proceso nuevo (como en la arena). Mediana de hasta 3 vueltas. Escala logarítmica: cada línea de la rejilla es ×10.</p>
<div class="rejilla" id="tiempos"></div>

<h2>Memoria máxima por sesión</h2>
<p class="sub">Pico de memoria residente del proceso durante la sesión. Escala logarítmica.</p>
<div class="rejilla" id="memoria"></div>

<details>
  <summary>Ver los datos en tabla</summary>
  <div class="tabla"><table id="tabla"></table></div>
</details>
</main>

<script type="application/json" id="datos">__DATOS__</script>
<script type="application/json" id="datosnav">__NAVEGADOR__</script>
<script type="application/json" id="datosreales">__REALES__</script>
<script>
"use strict";
const hist = JSON.parse(document.getElementById("datos").textContent);
const esLinze = e => e.motor === "Linze" || e.motor === "Lince";
const motorDe = (o, k) => o && (o[k] ?? (k === "linze" ? o.lince : k === "linze1" ? o.lince1 : undefined));
const ganaDe = o => o && (o.gana_linze ?? o.gana_lince);
const linze = hist.filter(esLinze);
const refs = hist.filter(e => e.motor === "pdf.js");
const ref = refs[refs.length - 1] || null; // la medida más reciente de pdf.js
const mejores = hist.filter(e => !esLinze(e) && e.motor !== "pdf.js");
const mejor = mejores[mejores.length - 1] || null; // mejor motor actual en pdf-arena (p. ej. Teseo)
const nav = JSON.parse(document.getElementById("datosnav").textContent);
const reales = JSON.parse(document.getElementById("datosreales").textContent);
// Las medidas del navegador, con la misma forma que las sesiones para usar el mismo gráfico.
const comoSesiones = (e, m) => Object.assign({}, e, { sesiones: Object.fromEntries(
  Object.entries(e[m]).map(([k, ms]) => [k, { estado: "ok", total: ms / 1000 }])) });
const navLinze = nav.map(e => comoSesiones(e, e.linze ? "linze" : "lince"));
const navRef = nav.length ? comoSesiones(nav[nav.length - 1], "pdfjs") : null;
const sesiones = [];
for (const e of hist) for (const s of Object.keys(e.sesiones)) if (!sesiones.includes(s)) sesiones.push(s);

const NOMBRES = {
  "mediana": "Página típica (mediana)",
  "p95": "Página pesada (percentil 95)",
  "suma": "Todas las páginas sumadas",
  "guiones": "guiones",
  "helipuerto": "helipuerto",
  "infinito p1": "infinito, página 1",
  "infinito p517283": "infinito, página 517 283",
  "infinito p999999": "infinito, página 999 999",
};
const nf = (v, d) => v.toLocaleString("es-ES", { maximumFractionDigits: d, minimumFractionDigits: 0 });
const seg = v => v == null ? "—" : v < 0.01 ? nf(v * 1000, 1) + " ms" : v < 10 ? nf(v, 2) + " s" : nf(v, 1) + " s";
const mb = v => v == null ? "—" : v >= 1000 ? nf(v / 1000, 1) + " GB" : nf(v, 0) + " MB";
const corto = it => it.split(" · ")[0];
const estadoTxt = r => r.estado === "tope" ? "no termina a tiempo" : "error: " + (r.error || "?");

{
  const ult = linze[linze.length - 1];
  const sem = ult && Object.values(ult.sesiones).find(s => s.semilla != null);
  const partes = [];
  partes.push(linze.length + (linze.length === 1 ? " iteración" : " iteraciones") + " de Linze medidas");
  if (ref) partes.push("referencia: " + ref.motor + " " + (ref.version || ""));
  if (mejor) partes.push("mejor actual en arena: " + mejor.motor + (mejor.version ? " " + mejor.version : ""));
  if (ult) partes.push(ult.maquina);
  if (sem) partes.push("PDFs de pdf-arena con la semilla " + sem.semilla);
  document.getElementById("sub").textContent = partes.join(" · ") + ".";
  const ley = document.getElementById("leyenda");
  const item = (color, txt) => {
    const s = document.createElement("span");
    const i = document.createElement("i"); i.className = "muestra"; i.style.borderColor = color;
    s.appendChild(i); s.appendChild(document.createTextNode(txt)); ley.appendChild(s);
  };
  item("var(--linze)", "Linze");
  if (mejor) item("var(--mejor)", mejor.motor + " (mejor actual en arena) / PDFium (uso diario)");
  else item("var(--mejor)", "PDFium (mejor motor actual en uso diario)");
  if (ref) item("var(--ref)", ref.motor + " (Paper Reader)");
}

{
  const ol = document.getElementById("iteraciones");
  for (const e of linze) {
    const li = document.createElement("li");
    const b = document.createElement("b"); b.textContent = corto(e.iteracion); li.appendChild(b);
    const resto = e.iteracion.split(" · ").slice(1).join(" · ");
    li.appendChild(document.createTextNode((resto ? " · " + resto : "") + " · "));
    const c = document.createElement("code"); c.textContent = e.commit || "—"; li.appendChild(c);
    li.appendChild(document.createTextNode(" · " + e.fecha.replace("T", " ")));
    ol.appendChild(li);
  }
  if (nav.length) {
    const u = nav[nav.length - 1];
    document.getElementById("navsub").textContent = `Primera página de ${nf(u.pdfs, 0)} PDFs, a 1200 px, dentro del lector. `
      + `Cuentan las ${nf(u.comparados, 0)} que dibujan los dos motores; Linze es más rápido en ${nf(ganaDe(u), 0)}. `
      + `En otras ${nf(u.respaldo, 0)} pasa el turno a pdf.js. La línea de pdf.js es la de la última medida. Escala logarítmica.`;
  }
  ol.style.listStyle = "none"; ol.style.paddingLeft = "0";
}

// Los PDFs reales: tabla de la última tanda y gráficas de evolución con PDFium (mejor motor actual).
{
  const u = reales[reales.length - 1], antes = reales[reales.length - 2];
  if (u) {
    document.getElementById("reales").hidden = false;
    document.getElementById("realessub").textContent = `Abrir y dibujar la primera página de ${nf(u.pdfs, 0)} PDFs recogidos de la web (SafeDocs), a 1200 px. `
      + `Tiempos de las ${nf(u.comparados, 0)} que abren todos. ${corto(u.iteracion)}, ${u.fecha}.`;
    const t = document.getElementById("tablareales");
    const fila = (celdas, tag, color) => {
      const tr = document.createElement("tr");
      celdas.forEach((c, i) => {
        const d = document.createElement(tag);
        if (i === 0 && color) {
          const dot = document.createElement("span"); dot.className = "punto"; dot.style.background = color;
          d.appendChild(dot); d.appendChild(document.createTextNode(c));
        } else d.textContent = c;
        if (i) { d.className = "n"; d.style.textAlign = "right"; }
        tr.appendChild(d);
      });
      t.appendChild(tr);
    };
    fila(["Motor", "Mediana", "Percentil 95", "Suma", "No abre", "Diferencia con PDFium"], "th");
    const N = [
      ["linze", "Linze, todos los hilos", "var(--linze)"],
      ["linze1", "Linze, un hilo (como en el navegador)", "var(--linze1)"],
      ["pdfium", "PDFium (Chrome · mejor motor actual)", "var(--mejor)"],
      ["mupdf", "MuPDF", "var(--ref)"],
    ];
    for (const [k, nombre, col] of N) {
      const m = motorDe(u.motores, k);
      fila([nombre, nf(m.mediana, 1) + " ms", nf(m.p95, 1) + " ms", nf(m.suma, 1) + " s", nf(m.fallos, 0),
        m.dif_mediana == null ? "—" : `${nf(m.dif_mediana, 1)} (p95 ${nf(m.dif_p95, 1)})`], "td", col);
    }
    if (u.chrome) for (const [k, n, col] of [["linze", "En Chrome: Linze", "var(--linze)"], ["pdfjs", "En Chrome: pdf.js", "var(--ref)"]]) {
      const m = motorDe(u.chrome.motores, k);
      fila([n, nf(m.mediana, 1) + " ms", nf(m.p95, 1) + " ms", nf(m.suma, 1) + " s", "—", "—"], "td", col);
    }
    const g = u.mas_rapido;
    let nota = `El más rápido de los tres: Linze en ${motorDe(g, "linze")}, PDFium en ${g.pdfium} y MuPDF en ${g.mupdf}. `;
    if (u.chrome) nota += `En Chrome son ${u.chrome.pdfs} de esos PDFs, y Linze gana en ${ganaDe(u.chrome)} de ${u.chrome.comparados}. `;
    nota += "La diferencia es la media por canal, de 0 a 255; la de MuPDF sirve de vara de medir. En las gráficas cada iteración muestra también el tiempo de PDFium y MuPDF en esa misma tanda. ";
    if (antes) {
      const ma = motorDe(antes.motores, "linze");
      nota += `En ${corto(antes.iteracion)} la diferencia de Linze era ${nf(ma.dif_mediana, 1)} (p95 ${nf(ma.dif_p95, 1)}).`;
    }
    document.getElementById("realesnota").textContent = nota;
  }
}

function graficoReales(contenedor, titulo, sub, campo, fmt, series) {
  const tarjeta = document.createElement("div");
  tarjeta.className = "tarjeta";
  contenedor.appendChild(tarjeta);
  const W = Math.max(280, tarjeta.clientWidth - 28), H = 230, m = { l: 52, r: 16, t: 24, b: 32 };
  const pw = W - m.l - m.r, ph = H - m.t - m.b;
  const h3 = document.createElement("h3"); h3.textContent = titulo; tarjeta.appendChild(h3);
  const ey = document.createElement("div"); ey.className = "eje-y"; ey.textContent = sub; tarjeta.appendChild(ey);
  const svg = el("svg", { viewBox: `0 0 ${W} ${H}`, role: "img" });
  tarjeta.appendChild(svg);
  const tip = document.createElement("div"); tip.className = "tooltip"; tarjeta.appendChild(tip);

  const vals = [];
  for (const e of reales) for (const s of series) {
    const v = motorDe(e.motores, s.k)?.[campo];
    if (v > 0) vals.push(v);
  }
  if (!vals.length) vals.push(1);
  const maxV = Math.max(...vals);
  const paso = Math.pow(10, Math.floor(Math.log10(maxV)));
  const hi = Math.ceil(maxV / paso) * paso;
  const y = v => m.t + ph - (v / hi) * ph;
  const n = Math.max(reales.length, 1);
  const x = i => m.l + (n === 1 ? pw / 2 : i * pw / (n - 1));

  for (let k = 0; k <= 4; k++) {
    const v = (hi * k) / 4, yy = y(v);
    el("line", { x1: m.l, x2: m.l + pw, y1: yy, y2: yy, stroke: k === 0 ? "var(--eje)" : "var(--rejilla)", "stroke-width": 1 }, svg);
    texto(svg, m.l - 8, yy + 4, fmt(v), { "text-anchor": "end" });
  }
  reales.forEach((e, i) => texto(svg, x(i), m.t + ph + 18, corto(e.iteracion), { "text-anchor": "middle" }));

  const etiqs = [];
  for (const s of series) {
    const pts = reales.map((e, i) => ({ i, v: motorDe(e.motores, s.k)?.[campo] })).filter(p => p.v != null);
    if (pts.length > 1) {
      const attrs = { points: pts.map(p => `${x(p.i)},${y(p.v)}`).join(" "), fill: "none",
        stroke: s.color, "stroke-width": s.w || 2, "stroke-linejoin": "round", "stroke-linecap": "round" };
      if (s.dash) attrs["stroke-dasharray"] = s.dash;
      el("polyline", attrs, svg);
    }
    for (const p of pts) {
      el("circle", { cx: x(p.i), cy: y(p.v), r: s.r || 4, fill: s.color, stroke: "var(--superficie)", "stroke-width": 1.8 }, svg);
    }
    const ult = pts[pts.length - 1];
    if (ult && s.etiqueta) etiqs.push({ y: y(ult.v), x: x(ult.i), txt: s.etiqueta + " · " + fmt(ult.v), color: s.color });
  }
  // Evitar que se pisen las etiquetas del último punto.
  etiqs.sort((a, b) => a.y - b.y);
  for (let i = 1; i < etiqs.length; i++) {
    if (etiqs[i].y - etiqs[i - 1].y < 16) etiqs[i].y = etiqs[i - 1].y + 16;
  }
  for (const e of etiqs) {
    const ancla = e.x > m.l + pw * 0.55 ? "end" : "start";
    texto(svg, e.x + (ancla === "end" ? -10 : 10), Math.min(Math.max(e.y - 2, m.t + 10), m.t + ph - 2), e.txt,
      { "text-anchor": ancla, class: "fuerte", style: `fill:${e.color}` });
  }

  const cruz = el("line", { y1: m.t, y2: m.t + ph, stroke: "var(--eje)", "stroke-width": 1, visibility: "hidden" }, svg);
  const zona = el("rect", { x: m.l - 20, y: m.t - 10, width: pw + 40, height: ph + 20, fill: "transparent" }, svg);
  const mostrar = ev => {
    const caja = svg.getBoundingClientRect();
    const px = (ev.clientX - caja.left) * W / caja.width;
    let idx = 0;
    reales.forEach((_, i) => { if (Math.abs(x(i) - px) < Math.abs(x(idx) - px)) idx = i; });
    const e = reales[idx];
    if (!e) return;
    cruz.setAttribute("x1", x(idx)); cruz.setAttribute("x2", x(idx)); cruz.setAttribute("visibility", "visible");
    tip.replaceChildren();
    const t = document.createElement("div"); t.className = "t"; t.textContent = e.iteracion + (e.commit ? " · " + e.commit : ""); tip.appendChild(t);
    const vp = e.motores.pdfium && e.motores.pdfium[campo];
    for (const s of series) {
      const v = motorDe(e.motores, s.k)?.[campo];
      if (v == null) continue;
      const f = document.createElement("div"); f.className = "fila";
      const c = document.createElement("span"); c.className = "clave"; c.style.borderColor = s.color;
      if (s.dash) c.style.borderTopStyle = "dashed";
      f.appendChild(c);
      const b = document.createElement("b"); b.textContent = fmt(v); f.appendChild(b);
      const sp = document.createElement("span"); sp.textContent = s.nombre; f.appendChild(sp);
      tip.appendChild(f);
      if (s.k !== "pdfium" && vp > 0 && v > 0) {
        const d = document.createElement("div"); d.className = "det";
        const r = v / vp;
        d.textContent = r <= 1 ? `×${nf(1 / r, 2)} más rápido que PDFium` : `×${nf(r, 2)} el tiempo de PDFium`;
        tip.appendChild(d);
      }
    }
    tip.style.display = "block";
    const tx = (x(idx) / W) * caja.width + (caja.left - tarjeta.getBoundingClientRect().left);
    tip.style.left = Math.min(Math.max(tx + 12, 8), tarjeta.clientWidth - tip.offsetWidth - 8) + "px";
    tip.style.top = "52px";
  };
  zona.addEventListener("pointermove", mostrar);
  zona.addEventListener("pointerdown", mostrar);
  zona.addEventListener("pointerleave", () => { tip.style.display = "none"; cruz.setAttribute("visibility", "hidden"); });
}

const SVGNS = "http://www.w3.org/2000/svg";
function el(tag, attrs, padre) {
  const n = document.createElementNS(SVGNS, tag);
  for (const k in attrs) n.setAttribute(k, attrs[k]);
  if (padre) padre.appendChild(n);
  return n;
}
function texto(padre, x, y, t, attrs) {
  const n = el("text", Object.assign({ x, y }, attrs || {}), padre);
  n.textContent = t;
  return n;
}

function grafico(contenedor, sid, campo, fmt, titulo, serie = linze, refe = ref, mejorRef = mejor) {
  const tarjeta = document.createElement("div");
  tarjeta.className = "tarjeta";
  contenedor.appendChild(tarjeta);
  // Se dibuja al ancho real de la tarjeta: el texto mantiene su tamaño en el móvil.
  const W = Math.max(280, tarjeta.clientWidth - 28), H = 250, m = { l: 52, r: 12, t: 26, b: 34 };
  const pw = W - m.l - m.r, ph = H - m.t - m.b;
  const h3 = document.createElement("h3"); h3.textContent = NOMBRES[sid] || sid; tarjeta.appendChild(h3);
  const ey = document.createElement("div"); ey.className = "eje-y"; ey.textContent = titulo; tarjeta.appendChild(ey);
  const svg = el("svg", { viewBox: `0 0 ${W} ${H}`, role: "img" });
  tarjeta.appendChild(svg);
  const tip = document.createElement("div"); tip.className = "tooltip"; tarjeta.appendChild(tip);

  const pts = serie.map((e, i) => ({ i, e, r: e.sesiones[sid] }));
  const rref = refe && refe.sesiones[sid];
  const rmej = mejorRef && mejorRef.sesiones[sid];
  const vals = pts.filter(p => p.r && p.r.estado === "ok").map(p => p.r[campo]).filter(v => v > 0);
  if (rref && rref.estado === "ok" && rref[campo] > 0) vals.push(rref[campo]);
  if (rref && rref.estado === "tope") vals.push(campo === "total" ? refe.tope : rref.pico_mb || 1);
  if (rmej && rmej.estado === "ok" && rmej[campo] > 0) vals.push(rmej[campo]);
  if (!vals.length) vals.push(1);
  let lo = Math.floor(Math.log10(Math.min(...vals)));
  let hi = Math.ceil(Math.log10(Math.max(...vals)));
  if (hi === lo) hi = lo + 1;
  const y = v => m.t + ph - (Math.log10(v) - lo) / (hi - lo) * ph;
  const n = Math.max(pts.length, 1);
  const x = i => m.l + (n === 1 ? pw / 2 : i * pw / (n - 1));

  svg.setAttribute("aria-label", `${NOMBRES[sid] || sid}: ${titulo} de Linze por iteración, con pdf.js${mejorRef ? " y " + mejorRef.motor : ""} de referencia`);
  // Rejilla y eje Y: una línea por potencia de 10.
  for (let k = lo; k <= hi; k++) {
    const v = Math.pow(10, k), yy = y(v);
    el("line", { x1: m.l, x2: m.l + pw, y1: yy, y2: yy, stroke: k === lo ? "var(--eje)" : "var(--rejilla)", "stroke-width": 1 }, svg);
    texto(svg, m.l - 8, yy + 4, fmt(v), { "text-anchor": "end" });
  }
  // Eje X: iteraciones.
  pts.forEach(p => texto(svg, x(p.i), m.t + ph + 18, corto(p.e.iteracion), { "text-anchor": "middle" }));

  // Referencia de pdf.js: su valor, o el tope si no terminó (en memoria, lo que llevaba al cortarlo).
  let notaRef = "", juntas = false;
  const refValor = rref ? (rref.estado === "ok" ? rref[campo]
    : rref.estado === "tope" ? (campo === "total" ? refe.tope : rref.pico_mb) : null) : null;
  if (refValor > 0) {
    const yy = y(refValor);
    el("line", { x1: m.l, x2: m.l + pw, y1: yy, y2: yy, stroke: "var(--ref)", "stroke-width": 2, "stroke-linecap": "round" }, svg);
    const et = rref.estado === "ok" ? "pdf.js · " + fmt(refValor)
      : campo === "total" ? "pdf.js · no termina en " + fmt(refValor) : "pdf.js · " + fmt(refValor) + " al cortarlo";
    const fin = [...pts].reverse().find(p => p.r && p.r.estado === "ok" && p.r[campo] > 0);
    juntas = !!fin && Math.abs(y(fin.r[campo]) - yy) < 30;
    texto(svg, m.l + pw / 2, juntas ? Math.max(yy, y(fin.r[campo])) + 17 : yy - 7, et, { "text-anchor": "middle", class: "fuerte" });
  } else if (rref) {
    notaRef = "pdf.js: " + estadoTxt(rref) + ".";
  }

  // Referencia del mejor motor actual (p. ej. Teseo en pdf-arena), en otro color.
  const mejValor = rmej && rmej.estado === "ok" && rmej[campo] > 0 ? rmej[campo] : null;
  if (mejValor > 0) {
    const yy = y(mejValor);
    el("line", { x1: m.l, x2: m.l + pw, y1: yy, y2: yy, stroke: "var(--mejor)", "stroke-width": 2, "stroke-dasharray": "6 4", "stroke-linecap": "round" }, svg);
    let dy = yy < m.t + 16 ? 16 : -7;
    if (refValor > 0 && Math.abs(y(refValor) - (yy + dy)) < 16) dy = dy < 0 ? 16 : -7;
    if (yy + dy > m.t + ph - 18) dy = -7;
    texto(svg, m.l + 6, yy + dy, mejorRef.motor + " · " + fmt(mejValor), { "text-anchor": "start", class: "fuerte", style: "fill:var(--mejor)" });
  }

  // Linze: tramos entre iteraciones que terminan; las que fallan, abajo con una ×.
  let tramo = [];
  const tramos = [];
  for (const p of pts) {
    if (p.r && p.r.estado === "ok" && p.r[campo] > 0) tramo.push(p);
    else { if (tramo.length) tramos.push(tramo); tramo = []; }
  }
  if (tramo.length) tramos.push(tramo);
  for (const t of tramos) {
    if (t.length > 1) el("polyline", { points: t.map(p => `${x(p.i)},${y(p.r[campo])}`).join(" "), fill: "none",
      stroke: "var(--linze)", "stroke-width": 2, "stroke-linejoin": "round", "stroke-linecap": "round" }, svg);
  }
  for (const p of pts) {
    if (p.r && p.r.estado === "ok" && p.r[campo] > 0) {
      el("circle", { cx: x(p.i), cy: y(p.r[campo]), r: 4.5, fill: "var(--linze)", stroke: "var(--superficie)", "stroke-width": 2 }, svg);
    } else if (p.r) {
      const cx = x(p.i), cy = m.t + ph - 10;
      el("path", { d: `M${cx - 4},${cy - 4}L${cx + 4},${cy + 4}M${cx + 4},${cy - 4}L${cx - 4},${cy + 4}`,
        stroke: "var(--linze)", "stroke-width": 2, "stroke-linecap": "round" }, svg);
      texto(svg, cx, cy - 9, p.r.estado === "tope" ? "tope" : "error", { "text-anchor": "middle" });
    }
  }
  // Etiqueta directa en el último punto bueno.
  const ultimo = [...pts].reverse().find(p => p.r && p.r.estado === "ok" && p.r[campo] > 0);
  if (ultimo) {
    const yy = y(ultimo.r[campo]);
    // Del lado contrario al que llega la línea, para no tacharla; lejos de la referencia y
    // dentro del área del gráfico.
    const previo = [...pts].reverse().find(p => p.i < ultimo.i && p.r && p.r.estado === "ok" && p.r[campo] > 0);
    const llegaDeArriba = previo && y(previo.r[campo]) < yy - 2;
    let abajo = llegaDeArriba;
    if (refValor > 0 && Math.abs(y(refValor) - (abajo ? yy + 16 : yy - 9)) < 14) abajo = !abajo;
    if (abajo && yy + 16 > m.t + ph - 2) abajo = false;
    if (juntas) abajo = false;
    const ancla = x(ultimo.i) > m.l + pw * 0.6 ? "end" : "start";
    texto(svg, x(ultimo.i) + (ancla === "end" ? -9 : 9), yy + (abajo ? 17 : -9), "Linze · " + fmt(ultimo.r[campo]),
      { "text-anchor": ancla, class: "fuerte" });
  }

  // Nota bajo el gráfico: tinta (para no confundir rápido con «no dibuja») y fallos de pdf.js.
  const notas = [];
  if (campo === "total" && ultimo && ultimo.r.tinta != null && rref && rref.tinta != null) {
    const tl = ultimo.r.tinta, tr = rref.tinta;
    if (tr > 0.5 && tl < tr * 0.2)
      notas.push(`Ojo: Linze aún no dibuja esta página (tinta ${nf(tl, 1)} % frente a ${nf(tr, 1)} % de pdf.js). La comparación de tiempo no es justa todavía.`);
    else notas.push(`Tinta en la página: Linze ${nf(tl, 1)} %, pdf.js ${nf(tr, 1)} %.`);
  }
  if (notaRef) notas.push(notaRef);
  if (notas.length) { const p = document.createElement("p"); p.className = "nota"; p.textContent = notas.join(" "); tarjeta.appendChild(p); }

  // Cruceta y tooltip.
  const cruz = el("line", { y1: m.t, y2: m.t + ph, stroke: "var(--eje)", "stroke-width": 1, visibility: "hidden" }, svg);
  const zona = el("rect", { x: m.l - 20, y: m.t - 10, width: pw + 40, height: ph + 20, fill: "transparent" }, svg);
  const fila = (color, valor, nombre, det) => {
    const f = document.createElement("div"); f.className = "fila";
    const c = document.createElement("span"); c.className = "clave"; c.style.borderColor = color; f.appendChild(c);
    const b = document.createElement("b"); b.textContent = valor; f.appendChild(b);
    const s = document.createElement("span"); s.textContent = nombre; f.appendChild(s);
    tip.appendChild(f);
    if (det) { const d = document.createElement("div"); d.className = "det"; d.textContent = det; tip.appendChild(d); }
  };
  const mostrar = ev => {
    const caja = svg.getBoundingClientRect();
    const px = (ev.clientX - caja.left) * W / caja.width;
    let mejor = 0;
    pts.forEach(p => { if (Math.abs(x(p.i) - px) < Math.abs(x(mejor) - px)) mejor = p.i; });
    const p = pts[mejor];
    if (!p) return;
    cruz.setAttribute("x1", x(p.i)); cruz.setAttribute("x2", x(p.i)); cruz.setAttribute("visibility", "visible");
    tip.replaceChildren();
    const t = document.createElement("div"); t.className = "t";
    t.textContent = p.e.iteracion + (p.e.commit ? " · " + p.e.commit : ""); tip.appendChild(t);
    if (p.r && p.r.estado === "ok") {
      const det = p.r.abrir == null ? "" : campo === "total"
        ? `abrir ${seg(p.r.abrir)} · página ${seg(p.r.pagina)} · tinta ${nf(p.r.tinta ?? 0, 1)} %`
        : `tiempo ${seg(p.r.total)}`;
      fila("var(--linze)", fmt(p.r[campo]), "Linze", det);
    } else if (p.r) fila("var(--linze)", "—", "Linze", estadoTxt(p.r));
    if (rmej && rmej.estado === "ok" && rmej[campo] > 0) {
      const vs = p.r && p.r.estado === "ok" && p.r[campo] > 0 ? rmej[campo] / p.r[campo] : null;
      const comp = vs == null ? "" : vs >= 1 ? `Linze ×${nf(vs, vs < 10 ? 2 : 0)} menos` : `Linze ×${nf(1 / vs, 2)} más`;
      fila("var(--mejor)", fmt(rmej[campo]), mejorRef.motor, comp);
    }
    if (rref) {
      if (rref.estado === "ok") {
        const vs = p.r && p.r.estado === "ok" && p.r[campo] > 0 ? rref[campo] / p.r[campo] : null;
        const comp = vs == null ? "" : vs >= 1 ? `Linze ×${nf(vs, vs < 10 ? 1 : 0)} menos` : `Linze ×${nf(1 / vs, 1)} más`;
        fila("var(--ref)", fmt(rref[campo]), "pdf.js", comp);
      } else if (rref.estado === "tope") {
        fila("var(--ref)", campo === "total" ? "> " + fmt(refe.tope) : "≥ " + fmt(rref.pico_mb), "pdf.js", "no termina en " + seg(refe.tope));
      } else fila("var(--ref)", "—", "pdf.js", estadoTxt(rref));
    }
    tip.style.display = "block";
    const tx = (x(p.i) / W) * caja.width + (caja.left - tarjeta.getBoundingClientRect().left);
    const ancho = tip.offsetWidth;
    tip.style.left = Math.min(Math.max(tx + 12, 8), tarjeta.clientWidth - ancho - 8) + "px";
    tip.style.top = "56px";
  };
  zona.addEventListener("pointermove", mostrar);
  zona.addEventListener("pointerdown", mostrar);
  zona.addEventListener("pointerleave", () => { tip.style.display = "none"; cruz.setAttribute("visibility", "hidden"); });
}

const fmtS = v => v < 1 ? (v < 0.001 ? nf(v * 1000, 2) + " ms" : nf(v * 1000, 0) + " ms") : nf(v, 0) + " s";
const fmtNav = v => v < 1 ? nf(v * 1000, v < 0.1 ? 1 : 0) + " ms" : nf(v, 1) + " s";
const fmtMB = v => v >= 1000 ? nf(v / 1000, v < 10000 ? 1 : 0) + " GB" : nf(v, 0) + " MB";
function dibujar() {
  const rg = document.getElementById("realesgraf");
  rg.replaceChildren();
  if (reales.length) {
    const seriesT = [
      { k: "linze", nombre: "Linze (todos los hilos)", etiqueta: "Linze", color: "var(--linze)", w: 2.2 },
      { k: "linze1", nombre: "Linze (un hilo)", etiqueta: "Linze 1h", color: "var(--linze1)", dash: "5 4", w: 1.8, r: 3.5 },
      { k: "pdfium", nombre: "PDFium (mejor motor actual)", etiqueta: "PDFium", color: "var(--mejor)", w: 2.2 },
      { k: "mupdf", nombre: "MuPDF", color: "var(--ref)", w: 1.5, r: 3 },
    ];
    const fmtMs = v => nf(v, v < 10 ? 1 : 0) + " ms";
    const fmtSeg = v => nf(v, 1) + " s";
    const fmtDif = v => nf(v, 1);
    graficoReales(rg, "Página típica (mediana)", "Tiempo (abrir + dibujar)", "mediana", fmtMs, seriesT);
    graficoReales(rg, "Página pesada (percentil 95)", "Tiempo (abrir + dibujar)", "p95", fmtMs, seriesT);
    graficoReales(rg, "Todos los PDFs sumados", "Tiempo total de la tanda", "suma", fmtSeg, seriesT);
    graficoReales(rg, "Diferencia visual con PDFium (p95)", "Error medio por canal (0–255)", "dif_p95", fmtDif, [
      { k: "linze", nombre: "Linze", etiqueta: "Linze", color: "var(--linze)", w: 2.2 },
      { k: "mupdf", nombre: "MuPDF (referencia)", etiqueta: "MuPDF", color: "var(--ref)", w: 2 },
    ]);
  }
  const t = document.getElementById("tiempos"), mem = document.getElementById("memoria");
  t.replaceChildren(); mem.replaceChildren();
  const enNav = document.getElementById("navegador");
  enNav.replaceChildren();
  if (navRef) for (const s of Object.keys(navRef.sesiones)) grafico(enNav, s, "total", fmtNav, "Tiempo de dibujo", navLinze, navRef, null);
  for (const s of sesiones) grafico(t, s, "total", fmtS, "Tiempo total (abrir + página)", linze, ref, mejor);
  for (const s of sesiones) grafico(mem, s, "pico_mb", fmtMB, "Memoria máxima", linze, ref, mejor);
}
dibujar();
{
  let ancho = window.innerWidth, espera = 0;
  window.addEventListener("resize", () => {
    clearTimeout(espera);
    espera = setTimeout(() => { if (window.innerWidth !== ancho) { ancho = window.innerWidth; dibujar(); } }, 150);
  });
}

// Tabla con todo.
{
  const t = document.getElementById("tabla");
  const cab = ["Iteración", "Motor", "Commit", "Fecha", "Sesión", "Estado", "Abrir", "Página", "Total", "Memoria", "Tinta"];
  const tr = document.createElement("tr");
  cab.forEach(c => { const th = document.createElement("th"); th.textContent = c; tr.appendChild(th); });
  t.appendChild(tr);
  for (const e of hist) for (const [s, r] of Object.entries(e.sesiones)) {
    const f = document.createElement("tr");
    const celdas = [e.iteracion, e.motor + (e.version ? " " + e.version : ""), e.commit || "—", e.fecha, NOMBRES[s] || s,
      r.estado === "ok" ? "ok" : estadoTxt(r), seg(r.abrir), seg(r.pagina), seg(r.total), mb(r.pico_mb),
      r.tinta == null ? "—" : nf(r.tinta, 2) + " %"];
    celdas.forEach((c, i) => { const td = document.createElement("td"); td.textContent = c; if (i >= 6) td.className = "n"; f.appendChild(td); });
    t.appendChild(f);
  }
}

// Tema: claro / oscuro / el del sistema.
{
  const b = document.getElementById("tema");
  const raiz = document.documentElement;
  let guardado = null;
  try { guardado = localStorage.getItem("tema"); } catch (_) {}
  if (guardado) raiz.dataset.theme = guardado;
  const pinta = () => { b.textContent = raiz.dataset.theme === "dark" ? "Oscuro" : raiz.dataset.theme === "light" ? "Claro" : "Sistema"; };
  pinta();
  b.addEventListener("click", () => {
    const sig = raiz.dataset.theme === "light" ? "dark" : raiz.dataset.theme === "dark" ? "" : "light";
    if (sig) raiz.dataset.theme = sig; else delete raiz.dataset.theme;
    try { sig ? localStorage.setItem("tema", sig) : localStorage.removeItem("tema"); } catch (_) {}
    pinta();
  });
}
</script>
</body>
</html>
"""

if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    main()
