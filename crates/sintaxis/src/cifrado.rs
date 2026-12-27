//! Documentos cifrados con contraseña (ISO 32000-1, 7.6, y las revisiones 5 y 6 de ISO 32000-2).

use filtros::{ErrorFiltro, Origen};

use crate::resumen::{Aes, Rc4, md5, sha256, sha384, sha512};
use crate::{Dic, Documento, Objeto, Ref, Resultado, Valor, error};

const RELLENO: [u8; 32] = [
    0x28, 0xbf, 0x4e, 0x5e, 0x4e, 0x75, 0x8a, 0x41, 0x64, 0x00, 0x4e, 0x56, 0xff, 0xfa, 0x01, 0x08, 0x2e, 0x2e, 0x00, 0xb6,
    0xd0, 0x68, 0x3e, 0x80, 0x2f, 0x0c, 0xa9, 0xfe, 0x64, 0x53, 0x69, 0x7a,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Metodo {
    Nada,
    Rc4,
    /// AES-128 con clave por objeto.
    Aes128,
    /// AES-256 con la clave del documento.
    Aes256,
}

/// Cómo se descifran las cadenas y los streams de un documento.
#[derive(Debug)]
pub struct Cifrado {
    clave: Vec<u8>,
    cadenas: Metodo,
    streams: Metodo,
}

/// El resumen de la revisión 6 (ISO 32000-2, algoritmo 2.B); el de la 5 es solo SHA-256.
fn resumen(clave: &[u8], sal: &[u8], u: &[u8], r: i64) -> Vec<u8> {
    let mut k = sha256(&[clave, sal, u].concat()).to_vec();
    if r < 6 {
        return k;
    }
    let mut i = 0;
    loop {
        let mut e = [clave, &k, u].concat().repeat(64);
        let mut iv = [0; 16];
        iv.copy_from_slice(&k[16..32]);
        Aes::new(&k[..16]).cifrar(iv, &mut e);
        k = match e[..16].iter().map(|&b| b as u32).sum::<u32>() % 3 {
            0 => sha256(&e).to_vec(),
            1 => sha384(&e),
            _ => sha512(&e),
        };
        i += 1;
        if i >= 64 && e.last().is_none_or(|&b| b as usize <= i - 32) {
            k.truncate(32);
            return k;
        }
    }
}

fn campo<'a>(doc: &'a Documento, dic: &'a Dic, k: &[u8]) -> Option<Valor<'a>> {
    dic.get(k).and_then(|o| doc.resolver(o).ok())
}

fn bytes_cadena<'a>(v: &'a Valor<'_>) -> &'a [u8] {
    match &**v {
        Objeto::Cadena(s) => s.as_slice(),
        _ => &[],
    }
}

impl Cifrado {
    /// `d`: el diccionario `/Encrypt` (sus claves se resuelven bajo demanda con `doc`).
    /// `id`: la primera cadena de `/ID`.
    pub fn new(doc: &Documento, d: &Dic, id: &[u8], contrasena: &[u8]) -> Resultado<Cifrado> {
        let ent = |k: &[u8]| campo(doc, d, k).and_then(|v| v.como_entero());
        if let Some(o) = d.get(b"Filter")
            && !doc.resolver(o).is_ok_and(|f| f.es_nombre(b"Standard"))
        {
            return Err(error!("cifrado que no es de contraseña"));
        }
        let (v, r) = (ent(b"V").unwrap_or(0), ent(b"R").unwrap_or(2));
        let cadena = |k: &[u8]| -> Resultado<Valor<'_>> {
            match campo(doc, d, k) {
                Some(v) if matches!(&*v, Objeto::Cadena(_)) => Ok(v),
                _ => Err(error!("/Encrypt sin /{}", String::from_utf8_lossy(k))),
            }
        };
        let cf = campo(doc, d, b"CF");
        let cf_dic = cf.as_deref().and_then(Objeto::como_dic);
        let metodo = |k: &[u8]| -> Metodo {
            if v < 4 {
                return Metodo::Rc4;
            }
            let Some(n) = campo(doc, d, k) else { return Metodo::Nada };
            let Some(n) = n.como_nombre() else { return Metodo::Nada };
            let Some(f) = cf_dic.and_then(|c| campo(doc, c, n.bytes())) else { return Metodo::Nada };
            let Some(f) = f.como_dic() else { return Metodo::Nada };
            let Some(cfm) = campo(doc, f, b"CFM") else { return Metodo::Nada };
            match cfm.como_nombre().map(|n| n.bytes()) {
                Some(b"V2") => Metodo::Rc4,
                Some(b"AESV2") => Metodo::Aes128,
                Some(b"AESV3") => Metodo::Aes256,
                _ => Metodo::Nada,
            }
        };
        let (cadenas, streams) = (metodo(b"StrF"), metodo(b"StmF"));
        // Solo se muestra el cuerpo en claro si el documento declara expresamente
        // que cifra adjuntos y deja las cadenas y los flujos de página sin cifrar.
        // Un filtro ausente, desconocido o ilegible no acredita esa condición.
        let identidad = |k: &[u8]| campo(doc, d, k).is_some_and(|o| o.es_nombre(b"Identity"));
        if matches!(v, 4 | 5) && identidad(b"StrF") && identidad(b"StmF") && metodo(b"EFF") != Metodo::Nada {
            return Ok(Cifrado { clave: Vec::new(), cadenas: Metodo::Nada, streams: Metodo::Nada });
        }
        let clave = if r >= 5 {
            let (u, ue, o, oe) = (cadena(b"U")?, cadena(b"UE")?, cadena(b"O")?, cadena(b"OE")?);
            clave_256(bytes_cadena(&u), bytes_cadena(&ue), bytes_cadena(&o), bytes_cadena(&oe), contrasena, r)
        } else {
            let bits = if v == 4 { 128 } else { ent(b"Length").unwrap_or(40) };
            let n = if v == 1 || r == 2 { 5 } else { (bits / 8).clamp(5, 16) as usize };
            let metadatos = !matches!(campo(doc, d, b"EncryptMetadata").as_deref(), Some(Objeto::Bool(false)));
            let (o, u) = (cadena(b"O")?, cadena(b"U")?);
            let datos = Clasico {
                o: bytes_cadena(&o),
                u: bytes_cadena(&u),
                p: ent(b"P").unwrap_or(0) as u32,
                id,
                r,
                n,
                metadatos,
            };
            datos.clave(contrasena)
        };
        let clave = clave.ok_or_else(|| error!("el documento pide contraseña"))?;
        Ok(Cifrado { clave, cadenas, streams })
    }

    fn clave_de(&self, m: Metodo, r: Ref) -> Vec<u8> {
        if m == Metodo::Aes256 {
            return self.clave.clone();
        }
        let mut k = self.clave.clone();
        k.extend_from_slice(&r.num.to_le_bytes()[..3]);
        k.extend_from_slice(&r.generacion.to_le_bytes());
        if m == Metodo::Aes128 {
            k.extend_from_slice(b"sAlT");
        }
        md5(&k)[..(self.clave.len() + 5).min(16)].to_vec()
    }

    /// Descifra todas las cadenas de un objeto.
    pub fn cadenas(&self, o: &mut Objeto, r: Ref) {
        if self.cadenas == Metodo::Nada {
            return;
        }
        let clave = self.clave_de(self.cadenas, r);
        let mut pila = vec![o];
        while let Some(o) = pila.pop() {
            match o {
                Objeto::Cadena(s) => self.cadena(s, &clave),
                Objeto::Array(a) => pila.extend(a),
                Objeto::Dic(d) => pila.extend(d.0.iter_mut().map(|e| &mut e.1)),
                Objeto::Flujo(f) => pila.extend(f.dic.0.iter_mut().map(|e| &mut e.1)),
                _ => {}
            }
        }
    }

    fn cadena(&self, s: &mut Vec<u8>, clave: &[u8]) {
        if self.cadenas == Metodo::Rc4 {
            return Rc4::new(clave).aplicar(s);
        }
        let Some((iv, d)) = s.split_first_chunk::<16>() else { return s.clear() };
        let (mut iv, mut d) = (*iv, d.to_vec());
        Aes::new(clave).descifrar(&mut iv, &mut d);
        let sobra = d.last().map_or(0, |&n| n as usize);
        if sobra <= 16 && sobra <= d.len() {
            d.truncate(d.len() - sobra);
        }
        *s = d;
    }

    /// Los datos de un stream, descifrados según se leen.
    pub fn stream(&self, o: Box<dyn Origen + Send>, r: Ref) -> Box<dyn Origen + Send> {
        match self.streams {
            Metodo::Nada => o,
            Metodo::Rc4 => Box::new(ConRc4 { o, c: Rc4::new(&self.clave_de(Metodo::Rc4, r)) }),
            m => Box::new(ConAes { o, c: Aes::new(&self.clave_de(m, r)), iv: None, listo: Vec::new(), dado: 0, resto: Vec::new(), fin: false }),
        }
    }
}

struct Clasico<'a> {
    o: &'a [u8],
    u: &'a [u8],
    p: u32,
    id: &'a [u8],
    r: i64,
    n: usize,
    metadatos: bool,
}

fn rellenar(c: &[u8]) -> Vec<u8> {
    c.iter().chain(&RELLENO).take(32).copied().collect()
}

impl Clasico<'_> {
    /// La clave, si la contraseña vale como la de usuario o como la de propietario.
    fn clave(&self, c: &[u8]) -> Option<Vec<u8>> {
        self.de_usuario(c).or_else(|| {
            let mut k = md5(&rellenar(c)).to_vec();
            if self.r >= 3 {
                (0..50).for_each(|_| k = md5(&k).to_vec());
            }
            let mut u = self.o.get(..32)?.to_vec();
            for i in (0..if self.r >= 3 { 20 } else { 1 }).rev() {
                let k: Vec<u8> = k[..self.n].iter().map(|b| b ^ i).collect();
                Rc4::new(&k).aplicar(&mut u);
            }
            self.de_usuario(&u)
        })
    }

    fn de_usuario(&self, c: &[u8]) -> Option<Vec<u8>> {
        let mut d = rellenar(c);
        d.extend_from_slice(self.o.get(..32)?);
        d.extend_from_slice(&self.p.to_le_bytes());
        d.extend_from_slice(self.id);
        if self.r >= 4 && !self.metadatos {
            d.extend_from_slice(&[0xff; 4]);
        }
        let mut k = md5(&d).to_vec();
        if self.r >= 3 {
            (0..50).for_each(|_| k = md5(&k[..self.n]).to_vec());
        }
        k.truncate(self.n);
        let vale = if self.r == 2 {
            let mut u = RELLENO.to_vec();
            Rc4::new(&k).aplicar(&mut u);
            self.u.get(..32)? == u
        } else {
            let mut u = md5(&[&RELLENO, self.id].concat()).to_vec();
            for i in 0..20 {
                Rc4::new(&k.iter().map(|b| b ^ i).collect::<Vec<_>>()).aplicar(&mut u);
            }
            self.u.get(..16)? == u
        };
        vale.then_some(k)
    }
}

fn clave_256(u: &[u8], ue: &[u8], o: &[u8], oe: &[u8], c: &[u8], r: i64) -> Option<Vec<u8>> {
    let c = &c[..c.len().min(127)];
    let (u48, ue, oe) = (u.get(..48)?, ue.get(..32)?, oe.get(..32)?);
    let abrir = |sal: &[u8], extra: &[u8], e: &[u8]| {
        let mut k = e.to_vec();
        Aes::new(&resumen(c, sal, extra, r)).descifrar(&mut [0; 16], &mut k);
        k
    };
    if resumen(c, &u[32..40], &[], r) == u[..32] {
        return Some(abrir(&u[40..48], &[], ue));
    }
    let o = o.get(..48)?;
    (resumen(c, &o[32..40], u48, r) == o[..32]).then(|| abrir(&o[40..48], u48, oe))
}

struct ConRc4 {
    o: Box<dyn Origen + Send>,
    c: Rc4,
}

impl Origen for ConRc4 {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        let n = self.o.leer(buf)?;
        self.c.aplicar(&mut buf[..n]);
        Ok(n)
    }
}

struct ConAes {
    o: Box<dyn Origen + Send>,
    c: Aes,
    iv: Option<[u8; 16]>,
    /// Descifrado y aún sin dar; el último bloque se retiene hasta saber si es el del relleno.
    listo: Vec<u8>,
    dado: usize,
    resto: Vec<u8>,
    fin: bool,
}

impl Origen for ConAes {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        loop {
            let guarda = if self.fin { 0 } else { 16 };
            let hay = self.listo.len().saturating_sub(self.dado + guarda);
            if hay > 0 {
                let n = hay.min(buf.len());
                buf[..n].copy_from_slice(&self.listo[self.dado..self.dado + n]);
                self.dado += n;
                return Ok(n);
            }
            if self.fin {
                return Ok(0);
            }
            self.listo.drain(..self.dado);
            self.dado = 0;
            let mut t = [0u8; 16 << 10];
            let n = self.o.leer(&mut t)?;
            if n == 0 {
                self.fin = true;
                let sobra = self.listo.last().map_or(0, |&n| n as usize);
                if (1..=16).contains(&sobra) && sobra <= self.listo.len() {
                    self.listo.truncate(self.listo.len() - sobra);
                }
                continue;
            }
            self.resto.extend_from_slice(&t[..n]);
            if self.iv.is_none() {
                let Some(v) = self.resto.first_chunk::<16>() else { continue };
                self.iv = Some(*v);
                self.resto.drain(..16);
            }
            let enteros = self.resto.len() / 16 * 16;
            let desde = self.listo.len();
            self.listo.extend(self.resto.drain(..enteros));
            if let Some(iv) = &mut self.iv {
                self.c.descifrar(iv, &mut self.listo[desde..]);
            }
        }
    }
}

#[cfg(test)]
mod pruebas {
    use std::sync::Arc;

    use crate::{Documento, FuenteMemoria};

    fn pdf_con_encrypt(encrypt: &str) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.7\n");
        let mut offs = vec![0usize];
        let mut obj = |n: usize, cuerpo: &str| {
            offs.push(out.len());
            out.extend_from_slice(format!("{n} 0 obj\n{cuerpo}\nendobj\n").as_bytes());
        };
        obj(1, "<< /Type /Catalog /Pages 2 0 R >>");
        obj(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        obj(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>");
        obj(4, "<< /Length 4 >>\nstream\n0 g\nendstream");
        obj(5, encrypt);
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offs.len()).as_bytes());
        for &o in &offs[1..] {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R /Encrypt 5 0 R /ID [<01> <01>] >>\nstartxref\n{xref}\n%%EOF\n", offs.len())
                .as_bytes(),
        );
        out
    }

    #[test]
    fn solo_adjuntos_cifrados_abre_sin_clave() {
        for auth in ["/AuthEvent /EFOpen", ""] {
            let enc = format!(
                "<< /Filter /Standard /V 5 /R 6 /Length 256 /P -4 /U <{u}> /O <{u}> /UE <{k}> /OE <{k}> \
                 /CF << /StdCF << {auth} /CFM /AESV3 /Length 32 >> >> /StmF /Identity /StrF /Identity /EFF /StdCF >>",
                u = "aa".repeat(48),
                k = "bb".repeat(32),
            );
            let doc = Documento::abrir(Arc::new(FuenteMemoria(pdf_con_encrypt(&enc)))).expect("debe abrir sin clave");
            assert_eq!(doc.paginas().expect("páginas").len(), 1);
        }
    }

    #[test]
    fn cifrado_de_documento_sigue_pidiendo_clave() {
        let enc = format!(
            "<< /Filter /Standard /V 5 /R 6 /Length 256 /P -4 /U <{u}> /O <{u}> /UE <{k}> /OE <{k}> \
             /CF << /StdCF << /AuthEvent /DocOpen /CFM /AESV3 /Length 32 >> >> /StmF /StdCF /StrF /StdCF >>",
            u = "aa".repeat(48),
            k = "bb".repeat(32),
        );
        for dic in [
            enc.clone(),
            enc.replace("/StmF /StdCF", "/StmF /Identity /EFF /StdCF"),
            enc.replace("/StrF /StdCF", "/StrF /Identity /EFF /StdCF"),
            enc.replace("/StmF /StdCF /StrF /StdCF", "/StmF /Invalido /StrF /Identity /EFF /StdCF"),
        ] {
            assert!(Documento::abrir(Arc::new(FuenteMemoria(pdf_con_encrypt(&dic)))).is_err());
        }
    }
}
