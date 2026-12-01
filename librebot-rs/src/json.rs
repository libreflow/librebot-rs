//! JSON minimal (parse + sérialise) sans aucune dépendance externe.
//! Utilisé pour la persistance de la mémoire du bot (`memory.json`) :
//! le projet évite serde pour garder une surface d'attaque et un binaire
//! minces, un parseur ~200 lignes suffit pour notre schéma contrôlé.

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn str(s: impl Into<String>) -> Json {
        Json::Str(s.into())
    }
    pub fn num(n: impl Into<f64>) -> Json {
        Json::Num(n.into())
    }
    pub fn int(n: i64) -> Json {
        Json::Num(n as f64)
    }
    pub fn arr(v: Vec<Json>) -> Json {
        Json::Arr(v)
    }
    pub fn obj(v: Vec<(String, Json)>) -> Json {
        Json::Obj(v)
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        self.as_f64().map(|n| n as i64)
    }
    pub fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Num(n) => {
                if !n.is_finite() {
                    // NaN/±inf ne sont pas du JSON valide : sérialisés en null.
                    out.push_str("null");
                } else if n.fract() == 0.0 && n.abs() < 9.0e15 {
                    out.push_str(&format!("{}", *n as i64));
                } else {
                    out.push_str(&format!("{n}"));
                }
            }
            Json::Str(s) => write_json_string(s, out),
            Json::Arr(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            Json::Obj(m) => {
                out.push('{');
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_string(k, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }

    /// Parse un document JSON complet (espace blanc autorisé autour).
    pub fn parse(input: &str) -> Result<Json, String> {
        let mut p = Parser {
            b: input.as_bytes(),
            i: 0,
        };
        p.skip_ws();
        let v = p.value()?;
        p.skip_ws();
        if p.i != p.b.len() {
            return Err(format!("caractères en trop à l'offset {}", p.i));
        }
        Ok(v)
    }
}

/// Sérialise en JSON compact (sans espaces superflus) via `to_string()`.
impl std::fmt::Display for Json {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = String::new();
        self.write(&mut out);
        f.write_str(&out)
    }
}

/// Sérialise une chaîne JSON : les caractères de contrôle (< 0x20) sont
/// échappés en `\u00XX` (ils ne sont jamais écrits tels quels dans la sortie).
fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

/// Profondeur maximale d'imbrication (objets/tableaux) : au-delà, le parse
/// échoue au lieu de saturer la pile par récursion.
const MAX_DEPTH: usize = 128;

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn expect(&mut self, c: u8) -> Result<(), String> {
        if self.peek() == Some(c) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!(
                "attendu '{}' à l'offset {}, trouvé {:?}",
                c as char,
                self.i,
                self.peek().map(|b| b as char)
            ))
        }
    }
    fn literal(&mut self, word: &str) -> Result<(), String> {
        if self.b[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            Ok(())
        } else {
            Err(format!("littéral '{}' attendu à l'offset {}", word, self.i))
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.value_depth(0)
    }

    fn value_depth(&mut self, depth: usize) -> Result<Json, String> {
        if depth > MAX_DEPTH {
            return Err(format!(
                "profondeur maximale ({MAX_DEPTH}) dépassée à l'offset {}",
                self.i
            ));
        }
        self.skip_ws();
        match self.peek() {
            None => Err("fin de document inattendue".into()),
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(c) if c == b'-' || c.is_ascii_digit() => self.number(),
            Some(c) => Err(format!(
                "caractère inattendu '{}' à l'offset {}",
                c as char, self.i
            )),
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, String> {
        self.expect(b'{')?;
        let mut m = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(Json::Obj(m));
        }
        loop {
            self.skip_ws();
            let k = self.string()?;
            self.skip_ws();
            self.expect(b':')?;
            let v = self.value_depth(depth + 1)?;
            m.push((k, v));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                }
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Json::Obj(m));
                }
                other => return Err(format!("attendu ',' ou '}}', trouvé {:?}", other)),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Json, String> {
        self.expect(b'[')?;
        let mut a = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(Json::Arr(a));
        }
        loop {
            a.push(self.value_depth(depth + 1)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                }
                Some(b']') => {
                    self.i += 1;
                    return Ok(Json::Arr(a));
                }
                other => return Err(format!("attendu ',' ou ']', trouvé {:?}", other)),
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut s = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err("chaîne non terminée".into());
            };
            self.i += 1;
            match c {
                b'"' => return Ok(s),
                b'\\' => {
                    let Some(e) = self.peek() else {
                        return Err("échappement non terminé".into());
                    };
                    self.i += 1;
                    match e {
                        b'"' => s.push('"'),
                        b'\\' => s.push('\\'),
                        b'/' => s.push('/'),
                        b'b' => s.push('\u{0008}'),
                        b'f' => s.push('\u{000C}'),
                        b'n' => s.push('\n'),
                        b'r' => s.push('\r'),
                        b't' => s.push('\t'),
                        b'u' => {
                            let cp = self.hex4()?;
                            if (0xD800..0xDC00).contains(&cp) {
                                // paire suppléante : \uXXXX\uYYYY
                                if self.peek() == Some(b'\\') {
                                    self.i += 1;
                                    self.expect(b'u')?;
                                    let lo = self.hex4()?;
                                    if (0xDC00..0xE000).contains(&lo) {
                                        let c = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                        s.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
                                    } else {
                                        s.push('\u{FFFD}');
                                        s.push(char::from_u32(lo).unwrap_or('\u{FFFD}'));
                                    }
                                } else {
                                    s.push('\u{FFFD}');
                                }
                            } else {
                                s.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                            }
                        }
                        other => return Err(format!("échappement invalide '\\{}'", other as char)),
                    }
                }
                _ => {
                    // UTF-8 multi-octets : recopier les octets tels quels.
                    let start = self.i - 1;
                    let len = utf8_len(c);
                    let end = (start + len).min(self.b.len());
                    match std::str::from_utf8(&self.b[start..end]) {
                        Ok(t) => s.push_str(t),
                        Err(_) => s.push('\u{FFFD}'),
                    }
                    self.i = end;
                }
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        if self.i + 4 > self.b.len() {
            return Err("\\u incomplet".into());
        }
        let mut v = 0u32;
        for k in 0..4 {
            let c = self.b[self.i + k];
            let d = match c {
                b'0'..=b'9' => (c - b'0') as u32,
                b'a'..=b'f' => (c - b'a' + 10) as u32,
                b'A'..=b'F' => (c - b'A' + 10) as u32,
                _ => return Err(format!("hex invalide à l'offset {}", self.i + k)),
            };
            v = v * 16 + d;
        }
        self.i += 4;
        Ok(v)
    }

    /// Nombre JSON strict (RFC 8259) : pas de zéro initial ("01"), au moins
    /// un chiffre après '.' ("1.") et après l'exposant ("1e").
    fn number(&mut self) -> Result<Json, String> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        // partie entière
        match self.peek() {
            Some(b'0') => {
                self.i += 1;
                if matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                    return Err(format!("zéro initial non autorisé à l'offset {start}"));
                }
            }
            Some(c) if c.is_ascii_digit() => {
                while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                    self.i += 1;
                }
            }
            _ => return Err(format!("chiffre attendu à l'offset {}", self.i)),
        }
        // partie décimale
        if self.peek() == Some(b'.') {
            self.i += 1;
            if !matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                return Err(format!("chiffre attendu après '.' à l'offset {}", self.i));
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        // exposant
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.i += 1;
            }
            if !matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                return Err(format!(
                    "chiffre attendu dans l'exposant à l'offset {}",
                    self.i
                ));
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        let txt = std::str::from_utf8(&self.b[start..self.i]).map_err(|e| e.to_string())?;
        txt.parse::<f64>()
            .map(Json::Num)
            .map_err(|_| format!("nombre invalide '{txt}' à l'offset {start}"))
    }
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else if first >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_imbrique() {
        let v = Json::obj(vec![
            ("name".into(), Json::str("librebot")),
            (
                "pos".into(),
                Json::arr(vec![Json::int(1), Json::int(-64), Json::int(300)]),
            ),
            ("ratio".into(), Json::num(2.5)),
            ("ok".into(), Json::Bool(true)),
            ("vide".into(), Json::Null),
            (
                "nested".into(),
                Json::obj(vec![(
                    "a".into(),
                    Json::arr(vec![Json::int(1), Json::int(2)]),
                )]),
            ),
        ]);
        let s = v.to_string();
        let back = Json::parse(&s).unwrap();
        assert_eq!(v, back);
    }

    #[test]
    fn echappements_et_unicode() {
        let v = Json::str("a\"b\\c\nd\te\u{1F600} café");
        let s = v.to_string();
        assert_eq!(s, "\"a\\\"b\\\\c\\nd\\te\u{1F600} café\"");
        assert_eq!(Json::parse(&s).unwrap(), v);
        // \u avec paire suppléante (😀 = D83D DE00)
        let parsed = Json::parse("\"\\ud83d\\ude00\"").unwrap();
        assert_eq!(parsed.as_str(), Some("\u{1F600}"));
        // \u simple
        let parsed = Json::parse("\"caf\\u00e9\"").unwrap();
        assert_eq!(parsed.as_str(), Some("café"));
    }

    #[test]
    fn nombres() {
        assert_eq!(Json::parse("42").unwrap(), Json::int(42));
        assert_eq!(Json::parse("-64").unwrap(), Json::int(-64));
        assert_eq!(Json::parse("2.5").unwrap(), Json::num(2.5));
        assert_eq!(Json::parse("1e3").unwrap(), Json::num(1000.0));
        assert_eq!(Json::parse("-0.5e-2").unwrap(), Json::num(-0.005));
        // entiers sérialisés sans point décimal
        assert_eq!(Json::int(7).to_string(), "7");
        assert_eq!(Json::num(2.5).to_string(), "2.5");
    }

    #[test]
    fn accesseurs() {
        let v = Json::parse(r#"{"a": [1, 2], "b": {"c": "x"}, "n": null}"#).unwrap();
        assert_eq!(v.get("a").unwrap().as_arr().unwrap().len(), 2);
        assert_eq!(v.get("b").unwrap().get("c").unwrap().as_str(), Some("x"));
        assert!(v.get("n").unwrap().as_bool().is_none());
        assert!(v.get("absent").is_none());
        assert_eq!(v.get("a").unwrap().as_arr().unwrap()[1].as_i64(), Some(2));
    }

    #[test]
    fn erreurs_propres() {
        assert!(Json::parse("").is_err());
        assert!(Json::parse("{").is_err());
        assert!(Json::parse("[1,").is_err());
        assert!(Json::parse("\"abc").is_err());
        assert!(Json::parse("{} x").is_err());
        assert!(Json::parse("tru").is_err());
        assert!(Json::parse("\"\\q\"").is_err());
        assert!(Json::parse("01x").is_err());
    }

    #[test]
    fn espaces_et_vides() {
        assert_eq!(Json::parse("  {  }  ").unwrap(), Json::Obj(vec![]));
        assert_eq!(Json::parse("\t[\n]\r\n").unwrap(), Json::Arr(vec![]));
        assert_eq!(Json::parse("null").unwrap(), Json::Null);
    }

    #[test]
    fn profondeur_imbrication_bornee() {
        // 200 000 '[' : Err rapidement (profondeur max 128), sans crash.
        let deep = "[".repeat(200_000);
        assert!(Json::parse(&deep).is_err());
        // 100 niveaux : sous la limite, le parse réussit.
        let ok = format!("{}1{}", "[".repeat(100), "]".repeat(100));
        let v = Json::parse(&ok).unwrap();
        let mut depth = 0;
        let mut cur = &v;
        while let Json::Arr(a) = cur {
            depth += 1;
            cur = &a[0];
        }
        assert_eq!(depth, 100);
        // 200 niveaux : au-delà de la limite → Err.
        let too_deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
        assert!(Json::parse(&too_deep).is_err());
    }

    #[test]
    fn nombres_stricts() {
        // zéros initiaux et chiffres manquants rejetés
        assert!(Json::parse("01").is_err());
        assert!(Json::parse("-01").is_err());
        assert!(Json::parse("1.").is_err());
        assert!(Json::parse("1e").is_err());
        assert!(Json::parse("1e+").is_err());
        assert!(Json::parse("-").is_err());
        // cas valides
        assert_eq!(Json::parse("0").unwrap(), Json::int(0));
        assert_eq!(Json::parse("-0").unwrap(), Json::int(0));
        assert_eq!(Json::parse("0.5").unwrap(), Json::num(0.5));
        assert_eq!(Json::parse("10").unwrap(), Json::int(10));
        assert_eq!(Json::parse("1e3").unwrap(), Json::num(1000.0));
        assert_eq!(Json::parse("-0.5e-2").unwrap(), Json::num(-0.005));
    }

    #[test]
    fn nan_inf_serialises_en_null() {
        assert_eq!(Json::num(f64::NAN).to_string(), "null");
        assert_eq!(Json::num(f64::INFINITY).to_string(), "null");
        assert_eq!(Json::num(f64::NEG_INFINITY).to_string(), "null");
        // un document avec null se reparse correctement
        assert_eq!(Json::parse("null").unwrap(), Json::Null);
    }

    #[test]
    fn caracteres_controle_echappes() {
        // Les caractères < 0x20 sont échappés en \u00XX à la sérialisation.
        let v = Json::str("a\u{0007}\u{001F}b");
        assert_eq!(v.to_string(), "\"a\\u0007\\u001fb\"");
        // roundtrip : le parse redonne la chaîne originale
        assert_eq!(Json::parse(&v.to_string()).unwrap(), v);
    }
}
