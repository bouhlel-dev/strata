#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub lexeme: String,
    pub pos: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    Ident,
    Integer,
    Float,
    String,
    // keywords
    Select,
    From,
    Where,
    Insert,
    Into,
    Values,
    Create,
    Table,
    Drop,
    If,
    Not,
    Exists,
    Null,
    Primary,
    Key,
    Int,
    BigInt,
    FloatKw,
    Bool,
    Text,
    Timestamp,
    True,
    False,
    And,
    Or,
    Order,
    By,
    Asc,
    Desc,
    Limit,
    As,
    Begin,
    Commit,
    Rollback,
    Savepoint,
    Release,
    Join,
    Inner,
    Left,
    Right,
    Full,
    Cross,
    On,
    Group,
    Having,
    Outer,
    To,
    With,
    Delete,
    Update,
    Set,
    Union,
    Intersect,
    Except,
    All,
    Distinct,
    Is,
    In,
    Between,
    Like,
    Offset,
    Case,
    When,
    Then,
    Else,
    End,
    // symbols
    Star,
    Comma,
    LParen,
    RParen,
    Semicolon,
    Dot,
    Eq,
    Neq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Plus,
    Minus,
    Slash,
    Eof,
}

pub struct Lexer {
    chars: Vec<char>,
    i: usize,
}

impl Lexer {
    pub fn new(input: &str) -> Self {
        Self {
            chars: input.chars().collect(),
            i: 0,
        }
    }

    pub fn tokenize(&mut self) -> Result<Vec<Token>, String> {
        let mut out = Vec::new();
        loop {
            let tok = self.next_token()?;
            let eof = tok.kind == TokenKind::Eof;
            out.push(tok);
            if eof {
                break;
            }
        }
        Ok(out)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.i).copied()
    }
    fn peek2(&self) -> Option<char> {
        self.chars.get(self.i + 1).copied()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += 1;
        Some(c)
    }

    fn next_token(&mut self) -> Result<Token, String> {
        self.skip_ws_and_comments();
        let pos = self.i;
        let Some(c) = self.peek() else {
            return Ok(Token {
                kind: TokenKind::Eof,
                lexeme: "".into(),
                pos,
            });
        };
        match c {
            '*' => {
                self.bump();
                Ok(tok(TokenKind::Star, "*", pos))
            }
            ',' => {
                self.bump();
                Ok(tok(TokenKind::Comma, ",", pos))
            }
            '(' => {
                self.bump();
                Ok(tok(TokenKind::LParen, "(", pos))
            }
            ')' => {
                self.bump();
                Ok(tok(TokenKind::RParen, ")", pos))
            }
            ';' => {
                self.bump();
                Ok(tok(TokenKind::Semicolon, ";", pos))
            }
            '.' => {
                self.bump();
                Ok(tok(TokenKind::Dot, ".", pos))
            }
            '+' => {
                self.bump();
                Ok(tok(TokenKind::Plus, "+", pos))
            }
            '-' => {
                if self.peek2() == Some('-') {
                    self.skip_line_comment();
                    return self.next_token();
                }
                self.bump();
                Ok(tok(TokenKind::Minus, "-", pos))
            }
            '/' => {
                self.bump();
                Ok(tok(TokenKind::Slash, "/", pos))
            }
            '=' => {
                self.bump();
                Ok(tok(TokenKind::Eq, "=", pos))
            }
            '<' => {
                self.bump();
                if self.peek() == Some('=') {
                    self.bump();
                    Ok(tok(TokenKind::LtEq, "<=", pos))
                } else if self.peek() == Some('>') {
                    self.bump();
                    Ok(tok(TokenKind::Neq, "<>", pos))
                } else {
                    Ok(tok(TokenKind::Lt, "<", pos))
                }
            }
            '>' => {
                self.bump();
                if self.peek() == Some('=') {
                    self.bump();
                    Ok(tok(TokenKind::GtEq, ">=", pos))
                } else {
                    Ok(tok(TokenKind::Gt, ">", pos))
                }
            }
            '!' => {
                self.bump();
                if self.peek() == Some('=') {
                    self.bump();
                    Ok(tok(TokenKind::Neq, "!=", pos))
                } else {
                    Err(format!("unexpected '!' at {pos}"))
                }
            }
            '\'' => self.string(),
            '"' => self.quoted_ident(),
            c if c.is_ascii_digit() => self.number(),
            c if is_ident_start(c) => self.ident_or_keyword(),
            _ => Err(format!("unexpected character '{c}' at {pos}")),
        }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while matches!(self.peek(), Some(c) if c.is_whitespace()) {
                self.i += 1;
            }
            if self.peek() == Some('-') && self.peek2() == Some('-') {
                self.skip_line_comment();
                continue;
            }
            break;
        }
    }
    fn skip_line_comment(&mut self) {
        while let Some(c) = self.bump() {
            if c == '\n' {
                break;
            }
        }
    }

    fn string(&mut self) -> Result<Token, String> {
        let pos = self.i;
        self.bump(); // '
        let mut s = String::new();
        loop {
            match self.bump() {
                Some('\'') => {
                    if self.peek() == Some('\'') {
                        self.bump();
                        s.push('\'');
                    }
                    // escaped ''
                    else {
                        break;
                    }
                }
                Some(c) => s.push(c),
                None => return Err(format!("unterminated string at {pos}")),
            }
        }
        Ok(Token {
            kind: TokenKind::String,
            lexeme: s,
            pos,
        })
    }

    fn quoted_ident(&mut self) -> Result<Token, String> {
        let pos = self.i;
        self.bump();
        let mut s = String::new();
        loop {
            match self.bump() {
                Some('"') => break,
                Some(c) => s.push(c),
                None => return Err(format!("unterminated quoted identifier at {pos}")),
            }
        }
        Ok(Token {
            kind: TokenKind::Ident,
            lexeme: s,
            pos,
        })
    }

    fn number(&mut self) -> Result<Token, String> {
        let pos = self.i;
        let mut s = String::new();
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            s.push(self.bump().unwrap());
        }
        if self.peek() == Some('.') && matches!(self.peek2(), Some(c) if c.is_ascii_digit()) {
            s.push(self.bump().unwrap());
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                s.push(self.bump().unwrap());
            }
            return Ok(Token {
                kind: TokenKind::Float,
                lexeme: s,
                pos,
            });
        }
        Ok(Token {
            kind: TokenKind::Integer,
            lexeme: s,
            pos,
        })
    }

    fn ident_or_keyword(&mut self) -> Result<Token, String> {
        let pos = self.i;
        let mut s = String::new();
        while matches!(self.peek(), Some(c) if is_ident_part(c)) {
            s.push(self.bump().unwrap());
        }
        let kind = keyword_kind(&s).unwrap_or(TokenKind::Ident);
        Ok(Token {
            kind,
            lexeme: s,
            pos,
        })
    }
}

fn tok(kind: TokenKind, lexeme: &str, pos: usize) -> Token {
    Token {
        kind,
        lexeme: lexeme.into(),
        pos,
    }
}
fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}
fn is_ident_part(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn keyword_kind(s: &str) -> Option<TokenKind> {
    Some(match s.to_ascii_uppercase().as_str() {
        "SELECT" => TokenKind::Select,
        "FROM" => TokenKind::From,
        "WHERE" => TokenKind::Where,
        "INSERT" => TokenKind::Insert,
        "INTO" => TokenKind::Into,
        "VALUES" => TokenKind::Values,
        "CREATE" => TokenKind::Create,
        "TABLE" => TokenKind::Table,
        "DROP" => TokenKind::Drop,
        "IF" => TokenKind::If,
        "NOT" => TokenKind::Not,
        "EXISTS" => TokenKind::Exists,
        "NULL" => TokenKind::Null,
        "PRIMARY" => TokenKind::Primary,
        "KEY" => TokenKind::Key,
        "INT" | "INTEGER" => TokenKind::Int,
        "BIGINT" => TokenKind::BigInt,
        "FLOAT" | "DOUBLE" => TokenKind::FloatKw,
        "BOOL" | "BOOLEAN" => TokenKind::Bool,
        "TEXT" | "VARCHAR" => TokenKind::Text,
        "TIMESTAMP" => TokenKind::Timestamp,
        "TRUE" => TokenKind::True,
        "FALSE" => TokenKind::False,
        "AND" => TokenKind::And,
        "OR" => TokenKind::Or,
        "ORDER" => TokenKind::Order,
        "BY" => TokenKind::By,
        "ASC" => TokenKind::Asc,
        "DESC" => TokenKind::Desc,
        "LIMIT" => TokenKind::Limit,
        "AS" => TokenKind::As,
        "JOIN" => TokenKind::Join,
        "INNER" => TokenKind::Inner,
        "LEFT" => TokenKind::Left,
        "RIGHT" => TokenKind::Right,
        "FULL" => TokenKind::Full,
        "CROSS" => TokenKind::Cross,
        "ON" => TokenKind::On,
        "GROUP" => TokenKind::Group,
        "HAVING" => TokenKind::Having,
        "OUTER" => TokenKind::Outer,
        "TO" => TokenKind::To,
        "WITH" => TokenKind::With,
        "DELETE" => TokenKind::Delete,
        "UPDATE" => TokenKind::Update,
        "SET" => TokenKind::Set,
        "UNION" => TokenKind::Union,
        "INTERSECT" => TokenKind::Intersect,
        "EXCEPT" => TokenKind::Except,
        "ALL" => TokenKind::All,
        "DISTINCT" => TokenKind::Distinct,
        "IS" => TokenKind::Is,
        "IN" => TokenKind::In,
        "BETWEEN" => TokenKind::Between,
        "LIKE" => TokenKind::Like,
        "OFFSET" => TokenKind::Offset,
        "CASE" => TokenKind::Case,
        "WHEN" => TokenKind::When,
        "THEN" => TokenKind::Then,
        "ELSE" => TokenKind::Else,
        "END" => TokenKind::End,
        "BEGIN" | "START" => TokenKind::Begin,
        "COMMIT" => TokenKind::Commit,
        "ROLLBACK" => TokenKind::Rollback,
        "SAVEPOINT" => TokenKind::Savepoint,
        "RELEASE" => TokenKind::Release,
        _ => return None,
    })
}
