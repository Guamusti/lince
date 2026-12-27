"""Regenera las tablas de dos bytes que lee fuentes/src/cmap.rs con los códecs de Python 3."""
from pathlib import Path

DATOS = Path(__file__).resolve().parents[1] / "crates" / "fuentes" / "datos"


def convertir(par, codificacion):
    try:
        valor = ord(bytes(par).decode(codificacion))
    except UnicodeDecodeError:
        valor = 0  # Sin correspondencia en esta tabla.
    return valor.to_bytes(2, "little")


def shift_jis(fila, columna):
    # Dos filas de JIS X 0208 por primer byte. Se saltan los intervalos reservados.
    primero = 0x81 + fila // 2 + (0x40 if fila >= 62 else 0)
    segundo = 0x9f + columna if fila % 2 else 0x40 + columna + int(columna >= 63)
    return primero, segundo


if __name__ == "__main__":
    gbk = ((a, b) for a in range(0x81, 0xff) for b in range(0x40, 0xff) if b != 0x7f)
    jis = (shift_jis(f, c) for f in range(94) for c in range(94))
    (DATOS / "gbk.bin").write_bytes(b"".join(convertir(par, "gbk") for par in gbk))
    (DATOS / "jis0208.bin").write_bytes(b"".join(convertir(par, "cp932") for par in jis))
