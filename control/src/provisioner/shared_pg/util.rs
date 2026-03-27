use super::Error;

/// A newtype used to parse received db_names and role_names, ensuring they are valid postgres
/// identifiers. The rules we enforce are stricter than Postgres, but the main goal here
/// is to prevent injection.
/// See https://www.postgresql.org/docs/current/sql-syntax-lexical.html#SQL-SYNTAX-IDENTIFIERS
#[derive(Clone)]
pub struct PgIdentifier(String);

impl PgIdentifier {
    pub fn parse(value: String) -> Result<Self, Error> {
        let mut err = vec![];

        if value
            .bytes()
            .next()
            .is_some_and(|byte| !byte.is_ascii_alphabetic())
        {
            err.push("identifier must start with a letter");
        }

        // Postgres also allows dollar signs, but we don't need that for our identifiers.
        if value
            .bytes()
            .any(|byte| !matches!(byte, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_'))
        {
            err.push("identifier contains invalid characters");
        }

        if value.len() > 63 {
            err.push("identifier is larger than 63 bytes");
        }

        if err.is_empty() {
            Ok(Self(value))
        } else {
            Err(Error::InvalidIdentifier(err.join(",")))
        }
    }
}

impl AsRef<str> for PgIdentifier {
    fn as_ref(&self) -> &str {
        &self.0
    }
}
