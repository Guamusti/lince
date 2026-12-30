//! Constructor de PDFs mínimos para los tests, con la xref clásica calculada de verdad.

#![allow(dead_code)]

pub struct Pdf {
    objetos: Vec<Vec<u8>>,
}

impl Pdf {
    pub fn new() -> Self {
        Self { objetos: Vec::new() }
    }

    /// Añade un objeto y devuelve su número.
    pub fn obj(&mut self, cuerpo: impl AsRef<[u8]>) -> usize {
        self.objetos.push(cuerpo.as_ref().to_vec());
        self.objetos.len()
    }

    /// Reserva un número para rellenarlo después con `poner`.
    pub fn reservar(&mut self) -> usize {
        self.obj(b"null")
    }

    pub fn poner(&mut self, num: usize, cuerpo: impl AsRef<[u8]>) {
        self.objetos[num - 1] = cuerpo.as_ref().to_vec();
    }

    /// Un stream sin comprimir.
    pub fn flujo(&mut self, dic_extra: &str, datos: &[u8]) -> usize {
        let mut c = format!("<<{dic_extra} /Length {}>>\nstream\n", datos.len()).into_bytes();
        c.extend_from_slice(datos);
        c.extend_from_slice(b"\nendstream");
        self.obj(c)
    }

    /// Un stream con FlateDecode.
    pub fn flujo_flate(&mut self, datos: &[u8]) -> usize {
        let z = miniz_oxide::deflate::compress_to_vec_zlib(datos, 6);
        self.flujo(" /Filter /FlateDecode", &z)
    }

    pub fn terminar(&self, raiz: usize) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in self.objetos.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", self.objetos.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {} /Root {raiz} 0 R >>\nstartxref\n{xref}\n%%EOF\n", self.objetos.len() + 1)
                .as_bytes(),
        );
        out
    }
}

/// Cómo se escribe el índice del fichero.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Indice {
    /// Tabla xref clásica.
    Clasica,
    /// Xref stream (PDF 1.5), con predictor PNG Up o sin él.
    Stream { predictor: bool },
    /// Tabla clásica para los objetos sueltos y `/XRefStm` para los comprimidos.
    Hibrido,
}

impl Pdf {
    /// Escribe el PDF con los objetos `comprimidos` dentro de un object stream (no pueden ser
    /// streams) y el índice pedido.
    pub fn terminar_con(&self, raiz: usize, comprimidos: &[usize], indice: Indice) -> Vec<u8> {
        if indice == Indice::Clasica {
            assert!(comprimidos.is_empty());
            return self.terminar(raiz);
        }
        let mut out = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let n = self.objetos.len();
        let stm = n + 1; // el object stream
        let xs = n + 2; // la xref stream
        // (tipo, campo 1, campo 2) por objeto 1..=n+2
        let mut ent = vec![(0u64, 0u64, 0u64); n + 3];
        ent[0] = (0, 0, 65535);
        let mut cabecera = String::new();
        let mut cuerpo = Vec::new();
        for (idx, &num) in comprimidos.iter().enumerate() {
            cabecera.push_str(&format!("{num} {} ", cuerpo.len()));
            cuerpo.extend_from_slice(&self.objetos[num - 1]);
            cuerpo.push(b'\n');
            ent[num] = (2, stm as u64, idx as u64);
        }
        for (i, o) in self.objetos.iter().enumerate() {
            if comprimidos.contains(&(i + 1)) {
                continue;
            }
            ent[i + 1] = (1, out.len() as u64, 0);
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let mut datos = cabecera.into_bytes();
        let primero = datos.len();
        datos.extend_from_slice(&cuerpo);
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&datos, 6);
        ent[stm] = (1, out.len() as u64, 0);
        out.extend_from_slice(
            format!(
                "{stm} 0 obj\n<< /Type /ObjStm /N {} /First {primero} /Filter /FlateDecode /Length {} >>\nstream\n",
                comprimidos.len(),
                z.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(&z);
        out.extend_from_slice(b"\nendstream\nendobj\n");

        let pos_xs = out.len();
        ent[xs] = (1, pos_xs as u64, 0);
        // W [1 4 2]
        let fila = |e: &(u64, u64, u64)| {
            let mut f = vec![e.0 as u8];
            f.extend_from_slice(&(e.1 as u32).to_be_bytes());
            f.extend_from_slice(&(e.2 as u16).to_be_bytes());
            f
        };
        let predictor = matches!(indice, Indice::Stream { predictor: true });
        let mut crudo = Vec::new();
        let mut previa = vec![0u8; 7];
        for e in &ent {
            let f = fila(e);
            if predictor {
                crudo.push(2); // PNG Up
                crudo.extend(f.iter().zip(&previa).map(|(a, b)| a.wrapping_sub(*b)));
                previa = f;
            } else {
                crudo.extend_from_slice(&f);
            }
        }
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&crudo, 6);
        let parms = if predictor { " /DecodeParms << /Columns 7 /Predictor 12 >>" } else { "" };
        let raiz_info = format!("/Root {raiz} 0 R");
        if indice == Indice::Hibrido {
            // Xref stream solo con los comprimidos, y tabla clásica con /XRefStm.
            out.extend_from_slice(
                format!(
                    "{xs} 0 obj\n<< /Type /XRef /Size {} /W [1 4 2] /Filter /FlateDecode /Length {} >>\nstream\n",
                    n + 3,
                    z.len()
                )
                .as_bytes(),
            );
            out.extend_from_slice(&z);
            out.extend_from_slice(b"\nendstream\nendobj\n");
            let pos_tabla = out.len();
            out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", n + 3).as_bytes());
            for e in &ent[1..] {
                if e.0 == 1 {
                    out.extend_from_slice(format!("{:010} 00000 n \n", e.1).as_bytes());
                } else {
                    out.extend_from_slice(b"0000000000 65535 f \n");
                }
            }
            out.extend_from_slice(
                format!("trailer\n<< /Size {} {raiz_info} /XRefStm {pos_xs} >>\nstartxref\n{pos_tabla}\n%%EOF\n", n + 3)
                    .as_bytes(),
            );
            return out;
        }
        out.extend_from_slice(
            format!(
                "{xs} 0 obj\n<< /Type /XRef /Size {} /W [1 4 2] {raiz_info}{parms} /Filter /FlateDecode /Length {} >>\nstream\n",
                n + 3,
                z.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(&z);
        out.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{pos_xs}\n%%EOF\n").as_bytes());
        out
    }
}

/// Un PDF de una página con el contenido dado (o varios streams) y la MediaBox dada.
pub fn una_pagina(media: &str, extra_pagina: &str, contenidos: &[&[u8]], flate: bool) -> Vec<u8> {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let pags = p.reservar();
    let refs: Vec<String> = contenidos
        .iter()
        .map(|c| {
            let n = if flate { p.flujo_flate(c) } else { p.flujo("", c) };
            format!("{n} 0 R")
        })
        .collect();
    let contents = if refs.len() == 1 { refs[0].clone() } else { format!("[{}]", refs.join(" ")) };
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox {media} {extra_pagina} /Resources << >> /Contents {contents} >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    p.terminar(cat)
}
