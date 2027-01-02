use crate::ast::*;
use crate::lexer::{Lexer, Token, TokenKind};

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

pub fn parse_sql(input: &str) -> Result<Vec<Statement>, String> {
    let mut lexer = Lexer::new(input);
    let tokens = lexer.tokenize()?;
    let mut p = Parser { tokens, pos: 0 };
    let mut stmts = Vec::new();
    while !p.at(TokenKind::Eof) {
        if p.at(TokenKind::Semicolon) {
            p.bump();
            continue;
        }
        stmts.push(p.parse_statement()?);
        if p.at(TokenKind::Semicolon) {
            p.bump();
        }
    }
    Ok(stmts)
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.tokens[self.pos]
    }
    fn at(&self, k: TokenKind) -> bool {
        self.peek().kind == k
    }
    fn bump(&mut self) -> Token {
        let t = self.tokens[self.pos].clone();
        if t.kind != TokenKind::Eof {
            self.pos += 1;
        }
        t
    }
    fn expect(&mut self, k: TokenKind) -> Result<Token, String> {
        if self.at(k.clone()) {
            Ok(self.bump())
        } else {
            Err(format!(
                "expected {:?} at pos {}, got {:?}",
                k,
                self.peek().pos,
                self.peek().kind
            ))
        }
    }
    fn consume_if(&mut self, k: TokenKind) -> bool {
        if self.at(k) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn parse_statement(&mut self) -> Result<Statement, String> {
        match &self.peek().kind {
            TokenKind::Create => self.parse_create(),
            TokenKind::Drop => self.parse_drop(),
            TokenKind::Insert => self.parse_insert(),
            TokenKind::Delete => self.parse_delete(),
            TokenKind::Update => self.parse_update(),
            TokenKind::Select | TokenKind::With => self.parse_select().map(Statement::Select),
            TokenKind::Begin => {
                self.bump();
                Ok(Statement::Begin(None))
            }
            TokenKind::Commit => {
                self.bump();
                Ok(Statement::Commit)
            }
            TokenKind::Rollback => {
                self.bump();
                if self.consume_if(TokenKind::To) {
                    if matches!(self.peek().kind, TokenKind::Savepoint)
                        || (matches!(self.peek().kind, TokenKind::Ident)
                            && self.peek().lexeme.eq_ignore_ascii_case("SAVEPOINT"))
                    {
                        self.bump();
                    }
                    let name = self.expect_ident()?;
                    Ok(Statement::Rollback(Some(name)))
                } else {
                    Ok(Statement::Rollback(None))
                }
            }
            TokenKind::Savepoint => {
                self.bump();
                let name = self.expect_ident()?;
                Ok(Statement::Savepoint(name))
            }
            TokenKind::Release => {
                self.bump();
                if matches!(self.peek().kind, TokenKind::Savepoint)
                    || (matches!(self.peek().kind, TokenKind::Ident)
                        && self.peek().lexeme.eq_ignore_ascii_case("SAVEPOINT"))
                {
                    self.bump();
                }
                let name = self.expect_ident()?;
                Ok(Statement::ReleaseSavepoint(name))
            }
            k => Err(format!(
                "unexpected token {:?} at pos {}",
                k,
                self.peek().pos
            )),
        }
    }

    fn parse_create(&mut self) -> Result<Statement, String> {
        self.expect(TokenKind::Create)?;
        self.expect(TokenKind::Table)?;
        let if_not_exists = if self.consume_if(TokenKind::If) {
            self.expect(TokenKind::Not)?;
            self.expect(TokenKind::Exists)?;
            true
        } else {
            false
        };
        let name = self.expect_ident()?;
        self.expect(TokenKind::LParen)?;
        let mut cols = Vec::new();
        loop {
            cols.push(self.parse_column_def()?);
            if !self.consume_if(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RParen)?;
        Ok(Statement::CreateTable(CreateTable {
            name,
            columns: cols,
            if_not_exists,
        }))
    }

    fn parse_column_def(&mut self) -> Result<ColumnDef, String> {
        let name = self.expect_ident()?;
        let data_type = self.parse_type()?;
        let mut nullable = true;
        let mut primary_key = false;
        loop {
            if self.consume_if(TokenKind::Primary) {
                self.expect(TokenKind::Key)?;
                primary_key = true;
                nullable = false;
                continue;
            }
            if self.consume_if(TokenKind::Not) {
                self.expect(TokenKind::Null)?;
                nullable = false;
                continue;
            }
            if self.consume_if(TokenKind::Null) {
                nullable = true;
                continue;
            }
            break;
        }
        Ok(ColumnDef {
            name,
            data_type,
            nullable,
            primary_key,
        })
    }

    fn parse_type(&mut self) -> Result<DataType, String> {
        let t = self.bump();
        Ok(match t.kind {
            TokenKind::Int => DataType::Int,
            TokenKind::BigInt => DataType::BigInt,
            TokenKind::FloatKw => DataType::Float,
            TokenKind::Bool => DataType::Bool,
            TokenKind::Text => DataType::Text,
            TokenKind::Timestamp => DataType::Timestamp,
            _ => return Err(format!("expected type at pos {}", t.pos)),
        })
    }

    fn parse_drop(&mut self) -> Result<Statement, String> {
        self.expect(TokenKind::Drop)?;
        self.expect(TokenKind::Table)?;
        let if_exists = if self.consume_if(TokenKind::If) {
            self.expect(TokenKind::Exists)?;
            true
        } else {
            false
        };
        let name = self.expect_ident()?;
        Ok(Statement::DropTable(DropTable { name, if_exists }))
    }

    fn parse_delete(&mut self) -> Result<Statement, String> {
        self.expect(TokenKind::Delete)?;
        self.expect(TokenKind::From)?;
        let table = self.expect_ident()?;
        let where_clause = if self.consume_if(TokenKind::Where) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(Statement::Delete(Delete {
            table,
            where_clause,
        }))
    }

    fn parse_update(&mut self) -> Result<Statement, String> {
        self.expect(TokenKind::Update)?;
        let table = self.expect_ident()?;
        self.expect(TokenKind::Set)?;
        let mut assignments = Vec::new();
        loop {
            let col = self.expect_ident()?;
            self.expect(TokenKind::Eq)?;
            let expr = self.parse_expr()?;
            assignments.push((col, expr));
            if !self.consume_if(TokenKind::Comma) {
                break;
            }
        }
        let where_clause = if self.consume_if(TokenKind::Where) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(Statement::Update(Update {
            table,
            assignments,
            where_clause,
        }))
    }

    fn parse_insert(&mut self) -> Result<Statement, String> {
        self.expect(TokenKind::Insert)?;
        self.expect(TokenKind::Into)?;
        let table = self.expect_ident()?;
        let columns = if self.consume_if(TokenKind::LParen) {
            let mut cols = vec![self.expect_ident()?];
            while self.consume_if(TokenKind::Comma) {
                cols.push(self.expect_ident()?);
            }
            self.expect(TokenKind::RParen)?;
            Some(cols)
        } else {
            None
        };
        self.expect(TokenKind::Values)?;
        let mut values = Vec::new();
        loop {
            self.expect(TokenKind::LParen)?;
            let mut row = vec![self.parse_expr()?];
            while self.consume_if(TokenKind::Comma) {
                row.push(self.parse_expr()?);
            }
            self.expect(TokenKind::RParen)?;
            values.push(row);
            if !self.consume_if(TokenKind::Comma) {
                break;
            }
        }
        Ok(Statement::Insert(Insert {
            table,
            columns,
            values,
        }))
    }

    fn parse_select(&mut self) -> Result<Select, String> {
        let mut sel = self.parse_select_core()?;
        loop {
            let op = if self.consume_if(TokenKind::Union) {
                SetOperator::Union
            } else if self.consume_if(TokenKind::Intersect) {
                SetOperator::Intersect
            } else if self.consume_if(TokenKind::Except) {
                SetOperator::Except
            } else {
                break;
            };
            let all = if self.consume_if(TokenKind::All) {
                true
            } else {
                self.consume_if(TokenKind::Distinct);
                false
            };
            let mut query = if self.consume_if(TokenKind::LParen) {
                let q = self.parse_select()?;
                self.expect(TokenKind::RParen)?;
                q
            } else {
                self.parse_select_core()?
            };
            // Trailing ORDER BY / LIMIT / OFFSET belongs to the whole set operation.
            sel.order_by = std::mem::take(&mut query.order_by);
            sel.limit = query.limit.take();
            sel.offset = query.offset.take();
            sel.set_ops.push(SetOperand {
                op,
                all,
                query: Box::new(query),
            });
        }
        Ok(sel)
    }

    fn parse_select_core(&mut self) -> Result<Select, String> {
        let mut with = Vec::new();
        if self.consume_if(TokenKind::With) {
            loop {
                let name = self.expect_ident()?;
                self.expect(TokenKind::As)?;
                self.expect(TokenKind::LParen)?;
                let q = self.parse_select()?;
                self.expect(TokenKind::RParen)?;
                with.push(Cte {
                    name,
                    query: Box::new(q),
                });
                if !self.consume_if(TokenKind::Comma) {
                    break;
                }
            }
        }
        self.expect(TokenKind::Select)?;
        let distinct = self.consume_if(TokenKind::Distinct);
        let mut items = Vec::new();
        loop {
            if self.consume_if(TokenKind::Star) {
                items.push(SelectItem::Wildcard);
            } else {
                let expr = self.parse_expr()?;
                let alias = if self.consume_if(TokenKind::As) {
                    Some(self.expect_ident()?)
                } else {
                    None
                };
                items.push(SelectItem::Expr { expr, alias });
            }
            if !self.consume_if(TokenKind::Comma) {
                break;
            }
        }
        let from = if self.consume_if(TokenKind::From) {
            Some(self.parse_from_item()?)
        } else {
            None
        };
        let where_clause = if self.consume_if(TokenKind::Where) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        let mut group_by = Vec::new();
        if self.consume_if(TokenKind::Group) {
            self.expect(TokenKind::By)?;
            loop {
                group_by.push(self.parse_expr()?);
                if !self.consume_if(TokenKind::Comma) {
                    break;
                }
            }
        }
        let having = if self.consume_if(TokenKind::Having) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        let mut order_by = Vec::new();
        if self.consume_if(TokenKind::Order) {
            self.expect(TokenKind::By)?;
            loop {
                let expr = self.parse_expr()?;
                let asc = if self.consume_if(TokenKind::Desc) {
                    false
                } else {
                    self.consume_if(TokenKind::Asc);
                    true
                };
                order_by.push(OrderBy { expr, asc });
                if !self.consume_if(TokenKind::Comma) {
                    break;
                }
            }
        }
        let limit = if self.consume_if(TokenKind::Limit) {
            let t = self.expect(TokenKind::Integer)?;
            Some(
                t.lexeme
                    .parse::<usize>()
                    .map_err(|_| format!("invalid limit at {}", t.pos))?,
            )
        } else {
            None
        };
        let offset = if self.consume_if(TokenKind::Offset) {
            let t = self.expect(TokenKind::Integer)?;
            Some(
                t.lexeme
                    .parse::<usize>()
                    .map_err(|_| format!("invalid offset at {}", t.pos))?,
            )
        } else {
            None
        };
        Ok(Select {
            with,
            distinct,
            items,
            from,
            where_clause,
            group_by,
            having,
            order_by,
            limit,
            offset,
            set_ops: Vec::new(),
        })
    }

    fn parse_from_item(&mut self) -> Result<FromItem, String> {
        let mut left = self.parse_table_ref()?;
        loop {
            let join_type = if self.consume_if(TokenKind::Join) {
                Some(JoinType::Inner)
            } else if self.consume_if(TokenKind::Inner) {
                self.expect(TokenKind::Join)?;
                Some(JoinType::Inner)
            } else if self.consume_if(TokenKind::Left) {
                self.consume_if(TokenKind::Outer);
                self.expect(TokenKind::Join)?;
                Some(JoinType::Left)
            } else if self.consume_if(TokenKind::Right) {
                self.consume_if(TokenKind::Outer);
                self.expect(TokenKind::Join)?;
                Some(JoinType::Right)
            } else if self.consume_if(TokenKind::Full) {
                self.consume_if(TokenKind::Outer);
                self.expect(TokenKind::Join)?;
                Some(JoinType::Full)
            } else if self.consume_if(TokenKind::Cross) {
                self.expect(TokenKind::Join)?;
                Some(JoinType::Cross)
            } else {
                None
            };
            let Some(jt) = join_type else {
                break;
            };
            let right = self.parse_table_ref()?;
            let on = if matches!(jt, JoinType::Cross) {
                None
            } else {
                self.expect(TokenKind::On)?;
                Some(self.parse_expr()?)
            };
            left = FromItem::Join {
                left: Box::new(left),
                right: Box::new(right),
                join_type: jt,
                on,
            };
        }
        Ok(left)
    }

    fn parse_table_ref(&mut self) -> Result<FromItem, String> {
        if self.consume_if(TokenKind::LParen) {
            let q = self.parse_select()?;
            self.expect(TokenKind::RParen)?;
            let alias = if self.consume_if(TokenKind::As) {
                self.expect_ident()?
            } else {
                self.expect_ident()?
            };
            return Ok(FromItem::Subquery {
                query: Box::new(q),
                alias,
            });
        }
        let name = self.expect_ident()?;
        let alias = if self.consume_if(TokenKind::As) {
            Some(self.expect_ident()?)
        } else if matches!(self.peek().kind, TokenKind::Ident)
            && !matches!(
                self.peek().lexeme.to_ascii_uppercase().as_str(),
                "WHERE"
                    | "GROUP"
                    | "ORDER"
                    | "LIMIT"
                    | "JOIN"
                    | "INNER"
                    | "LEFT"
                    | "RIGHT"
                    | "FULL"
                    | "CROSS"
                    | "ON"
                    | "HAVING"
            )
        {
            Some(self.expect_ident()?)
        } else {
            None
        };
        Ok(FromItem::Table(TableRef { name, alias }))
    }
    fn expect_ident(&mut self) -> Result<String, String> {
        let t = self.bump();
        match t.kind {
            TokenKind::Ident => Ok(t.lexeme),
            // allow some keywords as identifiers in loose contexts? keep strict for now
            _ => Err(format!(
                "expected identifier at pos {}, got {:?}",
                t.pos, t.kind
            )),
        }
    }

    // Pratt/precedence expression parser
    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        while self.consume_if(TokenKind::Or) {
            let right = self.parse_and()?;
            left = Expr::Binary {
                left: Box::new(left),
                op: BinaryOp::Or,
                right: Box::new(right),
            };
        }
        Ok(left)
    }
    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_cmp()?;
        while self.consume_if(TokenKind::And) {
            let right = self.parse_cmp()?;
            left = Expr::Binary {
                left: Box::new(left),
                op: BinaryOp::And,
                right: Box::new(right),
            };
        }
        Ok(left)
    }
    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_predicates()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Eq => BinaryOp::Eq,
                TokenKind::Neq => BinaryOp::Neq,
                TokenKind::Lt => BinaryOp::Lt,
                TokenKind::LtEq => BinaryOp::LtEq,
                TokenKind::Gt => BinaryOp::Gt,
                TokenKind::GtEq => BinaryOp::GtEq,
                _ => break,
            };
            self.bump();
            let right = self.parse_predicates()?;
            left = Expr::Binary {
                left: Box::new(left),
                op,
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_predicates(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_add()?;
        loop {
            if self.consume_if(TokenKind::Is) {
                let negated = self.consume_if(TokenKind::Not);
                self.expect(TokenKind::Null)?;
                left = Expr::IsNull {
                    expr: Box::new(left),
                    negated,
                };
                continue;
            }
            let negated = self.consume_if(TokenKind::Not);
            if self.consume_if(TokenKind::In) {
                self.expect(TokenKind::LParen)?;
                let mut values = Vec::new();
                if !self.at(TokenKind::RParen) {
                    loop {
                        values.push(self.parse_expr()?);
                        if !self.consume_if(TokenKind::Comma) {
                            break;
                        }
                    }
                }
                self.expect(TokenKind::RParen)?;
                left = Expr::In {
                    expr: Box::new(left),
                    values,
                    negated,
                };
            } else if self.consume_if(TokenKind::Between) {
                let low = self.parse_add()?;
                self.expect(TokenKind::And)?;
                let high = self.parse_add()?;
                left = Expr::Between {
                    expr: Box::new(left),
                    low: Box::new(low),
                    high: Box::new(high),
                    negated,
                };
            } else if self.consume_if(TokenKind::Like) {
                let pattern = self.parse_add()?;
                left = Expr::Like {
                    expr: Box::new(left),
                    pattern: Box::new(pattern),
                    negated,
                };
            } else {
                if negated {
                    return Err("expected IN, BETWEEN, or LIKE after NOT".into());
                }
                break;
            }
        }
        Ok(left)
    }
    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_mul()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.bump();
            let right = self.parse_mul()?;
            left = Expr::Binary {
                left: Box::new(left),
                op,
                right: Box::new(right),
            };
        }
        Ok(left)
    }
    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                _ => break,
            };
            self.bump();
            let right = self.parse_unary()?;
            left = Expr::Binary {
                left: Box::new(left),
                op,
                right: Box::new(right),
            };
        }
        Ok(left)
    }
    fn parse_unary(&mut self) -> Result<Expr, String> {
        if self.consume_if(TokenKind::Not) {
            return Ok(Expr::Unary {
                op: UnaryOp::Not,
                expr: Box::new(self.parse_unary()?),
            });
        }
        if self.consume_if(TokenKind::Minus) {
            return Ok(Expr::Unary {
                op: UnaryOp::Neg,
                expr: Box::new(self.parse_unary()?),
            });
        }
        self.parse_primary()
    }
    fn parse_primary(&mut self) -> Result<Expr, String> {
        let t = self.peek().clone();
        if t.kind == TokenKind::Case {
            self.bump();
            let operand = if self.at(TokenKind::When) {
                None
            } else {
                Some(Box::new(self.parse_expr()?))
            };
            let mut whens = Vec::new();
            while self.consume_if(TokenKind::When) {
                let cond = self.parse_expr()?;
                self.expect(TokenKind::Then)?;
                let result = self.parse_expr()?;
                whens.push((cond, result));
            }
            if whens.is_empty() {
                return Err("CASE requires at least one WHEN branch".into());
            }
            let else_expr = if self.consume_if(TokenKind::Else) {
                Some(Box::new(self.parse_expr()?))
            } else {
                None
            };
            self.expect(TokenKind::End)?;
            return Ok(Expr::Case {
                operand,
                whens,
                else_expr,
            });
        }
        match t.kind {
            TokenKind::Integer => {
                self.bump();
                Ok(Expr::Integer(
                    t.lexeme
                        .parse()
                        .map_err(|_| format!("bad int at {}", t.pos))?,
                ))
            }
            TokenKind::Float => {
                self.bump();
                Ok(Expr::Float(
                    t.lexeme
                        .parse()
                        .map_err(|_| format!("bad float at {}", t.pos))?,
                ))
            }
            TokenKind::String => {
                self.bump();
                Ok(Expr::String(t.lexeme))
            }
            TokenKind::True => {
                self.bump();
                Ok(Expr::Bool(true))
            }
            TokenKind::False => {
                self.bump();
                Ok(Expr::Bool(false))
            }
            TokenKind::Null => {
                self.bump();
                Ok(Expr::Null)
            }
            TokenKind::Ident => {
                self.bump();
                if self.consume_if(TokenKind::Dot) {
                    let col = self.expect_ident()?;
                    Ok(Expr::Qualified {
                        table: t.lexeme,
                        column: col,
                    })
                } else if self.consume_if(TokenKind::LParen) {
                    let mut args = Vec::new();
                    if !self.at(TokenKind::RParen) {
                        loop {
                            if self.consume_if(TokenKind::Star) {
                                args.push(Expr::Identifier("*".into()));
                            } else {
                                args.push(self.parse_expr()?);
                            }
                            if !self.consume_if(TokenKind::Comma) {
                                break;
                            }
                        }
                    }
                    self.expect(TokenKind::RParen)?;
                    Ok(Expr::FunctionCall {
                        name: t.lexeme,
                        args,
                    })
                } else {
                    Ok(Expr::Identifier(t.lexeme))
                }
            }
            TokenKind::LParen => {
                self.bump();
                let e = self.parse_expr()?;
                self.expect(TokenKind::RParen)?;
                Ok(Expr::Paren(Box::new(e)))
            }
            _ => Err(format!("unexpected token {:?} at pos {}", t.kind, t.pos)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_predicates() {
        let stmts = parse_sql(
            "SELECT * FROM t WHERE a IS NOT NULL AND b IN (1, 2) AND c BETWEEN 3 AND 5 AND d LIKE 'x%';",
        )
        .unwrap();
        let Statement::Select(sel) = &stmts[0] else {
            panic!("expected select");
        };
        fn flatten_and<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
            match e {
                Expr::Binary {
                    left,
                    op: BinaryOp::And,
                    right,
                } => {
                    flatten_and(left, out);
                    flatten_and(right, out);
                }
                _ => out.push(e),
            }
        }
        let mut parts = Vec::new();
        flatten_and(sel.where_clause.as_ref().unwrap(), &mut parts);
        assert_eq!(parts.len(), 4);
        assert!(matches!(parts[0], Expr::IsNull { negated: true, .. }));
        assert!(matches!(parts[1], Expr::In { negated: false, .. }));
        assert!(matches!(parts[2], Expr::Between { negated: false, .. }));
        assert!(matches!(parts[3], Expr::Like { negated: false, .. }));
    }

    #[test]
    fn parse_distinct_offset_case() {
        let stmts = parse_sql(
            "SELECT DISTINCT CASE WHEN x > 1 THEN 'big' ELSE 'small' END FROM t ORDER BY x LIMIT 5 OFFSET 2;",
        )
        .unwrap();
        let Statement::Select(sel) = &stmts[0] else {
            panic!("expected select");
        };
        assert!(sel.distinct);
        assert_eq!(sel.limit, Some(5));
        assert_eq!(sel.offset, Some(2));
        let SelectItem::Expr { expr, .. } = &sel.items[0] else {
            panic!("expected expression");
        };
        assert!(matches!(expr, Expr::Case { whens, .. } if whens.len() == 1));
    }

    #[test]
    fn parse_create_insert_select() {
        let stmts = parse_sql(
            r#"
            CREATE TABLE users (id INT PRIMARY KEY, name TEXT NOT NULL, active BOOL);
            INSERT INTO users (id, name, active) VALUES (1, 'Alice', true), (2, 'Bob', false);
            SELECT id, name FROM users WHERE active = true ORDER BY id DESC LIMIT 10;
        "#,
        )
        .unwrap();
        assert_eq!(stmts.len(), 3);
        match &stmts[0] {
            Statement::CreateTable(c) => {
                assert_eq!(c.name, "users");
                assert_eq!(c.columns.len(), 3);
            }
            _ => panic!("expected create"),
        }
        match &stmts[2] {
            Statement::Select(s) => {
                assert_eq!(s.items.len(), 2);
                assert!(s.where_clause.is_some());
                assert_eq!(s.limit, Some(10));
            }
            _ => panic!("expected select"),
        }
    }
}
