//! Lecteur NBT minimal (tags 0-12) + extraction de texte des composants de chat.

#[derive(Debug, Clone, PartialEq)]
pub enum Nbt {
    End,
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    ByteArray(Vec<u8>),
    String(String),
    List(Vec<Nbt>),
    Compound(Vec<(String, Nbt)>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

/// Profondeur maximale d'imbrication (List/Compound) : au-delà, le parse
/// échoue (`None`) au lieu de saturer la pile par récursion.
const MAX_DEPTH: usize = 512;

pub fn parse(buf: &mut &[u8]) -> Option<Nbt> {
    let tag = first(buf)?;
    value(buf, tag, 0)
}

fn first(buf: &mut &[u8]) -> Option<u8> {
    if buf.is_empty() {
        return None;
    }
    let b = buf[0];
    *buf = &buf[1..];
    Some(b)
}

fn u16be(buf: &mut &[u8]) -> Option<u16> {
    if buf.len() < 2 {
        return None;
    }
    let v = u16::from_be_bytes([buf[0], buf[1]]);
    *buf = &buf[2..];
    Some(v)
}

fn string(buf: &mut &[u8]) -> Option<String> {
    let len = u16be(buf)? as usize;
    if buf.len() < len {
        return None;
    }
    let s = String::from_utf8_lossy(&buf[..len]).into_owned();
    *buf = &buf[len..];
    Some(s)
}

fn int(buf: &mut &[u8]) -> Option<i32> {
    if buf.len() < 4 {
        return None;
    }
    let v = i32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    *buf = &buf[4..];
    Some(v)
}

/// Lit un i64 big endian (8 octets) — utilisé par les tags Long et LongArray.
fn long(buf: &mut &[u8]) -> Option<i64> {
    if buf.len() < 8 {
        return None;
    }
    let mut b = [0u8; 8];
    b.copy_from_slice(&buf[..8]);
    *buf = &buf[8..];
    Some(i64::from_be_bytes(b))
}

/// Longueur de tableau lue en i32 ; négative → `None` (évite un `as usize`
/// énorme qui provoquerait une allocation ou un slice hors limites).
fn count(buf: &mut &[u8]) -> Option<usize> {
    let n = int(buf)?;
    if n < 0 {
        return None;
    }
    Some(n as usize)
}

fn value(buf: &mut &[u8], tag: u8, depth: usize) -> Option<Nbt> {
    if depth > MAX_DEPTH {
        return None;
    }
    Some(match tag {
        0 => Nbt::End,
        1 => Nbt::Byte(first(buf)? as i8),
        2 => {
            let v = u16be(buf)?;
            Nbt::Short(v as i16)
        }
        3 => Nbt::Int(int(buf)?),
        4 => Nbt::Long(long(buf)?),
        5 => Nbt::Float(f32::from_bits(int(buf)? as u32)),
        6 => Nbt::Double(f64::from_bits(long(buf)? as u64)),
        7 => {
            let n = count(buf)?;
            if buf.len() < n {
                return None;
            }
            let v = buf[..n].to_vec();
            *buf = &buf[n..];
            Nbt::ByteArray(v)
        }
        8 => Nbt::String(string(buf)?),
        9 => {
            let el = first(buf)?;
            let n = count(buf)?;
            // TAG_End (0) comme type d'élément n'est valide qu'avec n == 0
            // (liste vide) : sinon le parse échoue au lieu d'allouer n
            // éléments fantômes.
            if el == 0 && n != 0 {
                return None;
            }
            let mut items = Vec::with_capacity(n.min(1024));
            for _ in 0..n {
                items.push(value(buf, el, depth + 1)?);
            }
            Nbt::List(items)
        }
        10 => {
            let mut entries = Vec::new();
            loop {
                let t = first(buf)?;
                if t == 0 {
                    break;
                }
                let name = string(buf)?;
                let v = value(buf, t, depth + 1)?;
                entries.push((name, v));
            }
            Nbt::Compound(entries)
        }
        11 => {
            let n = count(buf)?;
            let mut items = Vec::with_capacity(n.min(4096));
            for _ in 0..n {
                items.push(int(buf)?);
            }
            Nbt::IntArray(items)
        }
        12 => {
            let n = count(buf)?;
            let mut items = Vec::with_capacity(n.min(4096));
            for _ in 0..n {
                items.push(long(buf)?);
            }
            Nbt::LongArray(items)
        }
        _ => return None,
    })
}

/// Extrait le texte affichable d'un composant de chat (text, extra, translate).
pub fn text(n: &Nbt) -> String {
    let mut out = String::new();
    collect(n, &mut out);
    out
}

fn collect(n: &Nbt, out: &mut String) {
    match n {
        Nbt::String(s) => out.push_str(s),
        Nbt::List(items) => {
            for i in items {
                collect(i, out);
            }
        }
        Nbt::Compound(entries) => {
            for (k, v) in entries {
                match k.as_str() {
                    "text" => collect(v, out),
                    "extra" => collect(v, out),
                    "translate" => {
                        if let Nbt::String(t) = v {
                            out.push_str(t);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compound(text: &str) -> Vec<u8> {
        let mut b = vec![10u8];
        b.push(8);
        b.extend_from_slice(&4u16.to_be_bytes());
        b.extend_from_slice(b"text");
        b.extend_from_slice(&(text.len() as u16).to_be_bytes());
        b.extend_from_slice(text.as_bytes());
        b.push(0);
        b
    }

    #[test]
    fn parse_et_texte() {
        let mut buf: &[u8] = &compound("Bonjour");
        let n = parse(&mut buf).unwrap();
        assert_eq!(text(&n), "Bonjour");
    }

    #[test]
    fn liste_avec_tag_end_et_count_non_nul_echoue() {
        // [09 00 FF FF FF 7F] : List, élément TAG_End, n = 0x7FFFFFFF → None
        // (pas d'allocation de n éléments).
        let mut buf: &[u8] = &[0x09, 0x00, 0xFF, 0xFF, 0xFF, 0x7F];
        assert!(parse(&mut buf).is_none());
        // Liste vide avec TAG_End et n = 0 : valide.
        let mut buf: &[u8] = &[0x09, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert!(matches!(parse(&mut buf), Some(Nbt::List(v)) if v.is_empty()));
    }

    #[test]
    fn profondeur_imbrication_bornee() {
        // Encodage d'une liste imbriquée : le tag initial (0x09) puis, par
        // niveau, [type_élément=0x09, count=1] (5 octets) ; la liste la plus
        // profonde est [0x00, count=0] (vide).
        let nested = |levels: usize| -> Vec<u8> {
            let mut b = vec![0x09];
            for _ in 0..levels {
                b.extend_from_slice(&[0x09, 0x00, 0x00, 0x00, 0x01]);
            }
            b.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x00]);
            b
        };
        // 100 000 niveaux : le parse échoue vite (profondeur max 512) sans
        // saturer la pile.
        let mut buf: &[u8] = &nested(100_000);
        assert!(parse(&mut buf).is_none());
        // 100 niveaux : sous la limite, le parse réussit.
        let mut buf: &[u8] = &nested(100);
        assert!(matches!(parse(&mut buf), Some(Nbt::List(_))));
        // 600 niveaux : au-delà de la limite → None.
        let mut buf: &[u8] = &nested(600);
        assert!(parse(&mut buf).is_none());
    }

    #[test]
    fn long_lu_sur_8_octets_roundtrip() {
        // Compound { "x": Long(0x0102030405060708) }
        let mut b = vec![0x0Au8];
        b.push(0x04); // tag Long
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(b"x");
        b.extend_from_slice(&0x0102030405060708i64.to_be_bytes());
        b.push(0x00); // fin du compound
        let mut buf: &[u8] = &b;
        let n = parse(&mut buf).unwrap();
        // Le buffer doit être entièrement consommé (les 8 octets du Long lus).
        assert!(buf.is_empty());
        match n {
            Nbt::Compound(entries) => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].0, "x");
                assert_eq!(entries[0].1, Nbt::Long(0x0102030405060708));
            }
            _ => panic!("attendu Compound"),
        }
        // Un Long tronqué (4 octets) doit échouer, pas lire un Int à la place.
        let mut short = vec![0x0Au8, 0x04, 0x00, 0x01, b'x'];
        short.extend_from_slice(&[0x01, 0x02, 0x03, 0x04]);
        let mut buf: &[u8] = &short;
        assert!(parse(&mut buf).is_none());
    }

    #[test]
    fn compte_negatif_rejete() {
        // ByteArray avec longueur négative : None, pas de `as usize` géant.
        let mut buf: &[u8] = &[0x07, 0xFF, 0xFF, 0xFF, 0xFF];
        assert!(parse(&mut buf).is_none());
    }
}
