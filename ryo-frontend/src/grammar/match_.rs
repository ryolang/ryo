//! Match-expression grammar (M12): `match scrutinee:` plus one or more
//! `pattern: body` arms, and the match-arm pattern grammar — literals
//! (`42`, `-1`, `"quit"`, `true`), enum variants (`Option.Some(v)`,
//! `Red`, `Coords{x=px}`), wildcards, and the M10 anonymous/positional
//! shapes widened with literal field targets (`{x=0, y=_}`, `(0, _)`).
//! Split out of `grammar.rs` (R2). Match is an EXPRESSION atom: it
//! nests anywhere the shared expression parser is valid.
//!
//! Arm bodies come in three shapes, tried in order:
//!
//! - expression arm (`Some(v): v + 1`) — the expression must reach a
//!   line end, so an `= value` tail (an assignment statement) fails
//!   this alternative and falls through to the statement arm;
//! - single-line statement arm (`Err(e): return e`) — wraps into a
//!   one-element `StmtList`;
//! - block arm (`Some(v):` + indented statements) — normalizes to a
//!   `StmtList` like the single-line form, so downstream lowering
//!   never needs a `return`-as-expression shape.
//!
//! Arm lines mirror `struct_tail_parser`'s field lines: newline-
//! separated, blank lines tolerated, the block-final arm may sit
//! directly against the `Dedent`.
//!
//! Pattern grammar notes:
//!
//! - `_` lexes as an ordinary identifier and is recognized by name
//!   (the M10 rule);
//! - a whole-arm bare lowercase identifier is rejected with a targeted
//!   diagnostic (did-you-mean a variant pattern) — bindings live in
//!   payload positions — while nested binds (`(a, b)`, `{x, y}`)
//!   stay legal, so the rejection lives on the arm, not the pattern;
//! - variant payload literals are deferred with nested patterns:
//!   paren args bind or skip (`Circle(radius)`, `Pair(a, b)`), brace
//!   args also allow puns (`Coords{x}`) but a `name = literal` target
//!   is diagnosed as not-yet-supported and recovered as a wildcard;
//! - a leading `{`/`(` disambiguates to the anonymous/positional
//!   shapes — there is no struct-literal meaning in pattern position.

use super::*;
use chumsky::{
    error::{LabelError, RichPattern},
    input::ValueInput,
    util::MaybeRef,
};

/// `match scrutinee:` + indented arm block (M12). `arms` is the
/// shared [`match_arms_parser`] instance, built once per expression
/// grammar and also used by direct-arm `catch`.
pub(super) fn match_expression_parser<'a, I>(
    expr: impl Parser<'a, I, ExprId, PExtra<'a>> + Clone + 'a,
    arms: impl Parser<'a, I, MatchArmList, PExtra<'a>> + Clone + 'a,
) -> impl Parser<'a, I, ExprId, PExtra<'a>> + Clone + 'a
where
    I: ValueInput<'a, Token = Token, Span = SimpleSpan>,
{
    just(Token::Match)
        .ignore_then(with_postfix_recovery_context(
            expr,
            recovery_delimiter(Token::Colon, false),
        ))
        .then_ignore(just(Token::Colon))
        .then(with_postfix_recovery_context(
            arms,
            enter_arm_recovery(ArmRecovery::Match),
        ))
        .map_with(|(scrutinee, arms), e: &mut Mx<'a, '_, I>| {
            let span = crate::spans::cspan(e.span());
            e.state().match_expr_with_arms(scrutinee, arms, span)
        })
        .boxed()
}

/// Expression, single-statement, and indented-block arm bodies.
pub(super) fn match_arm_body_parser<'a, I>(
    expr: impl Parser<'a, I, ExprId, PExtra<'a>> + Clone + 'a,
) -> impl Parser<'a, I, MatchArmBody, PExtra<'a>> + Clone + 'a
where
    I: ValueInput<'a, Token = Token, Span = SimpleSpan>,
{
    let stmt = body_statement_parser(expr.clone());
    let tail = require_newlines().or(peek_terminator(Token::Dedent));
    choice((
        expr.clone()
            .then_ignore(tail.clone())
            .map(MatchArmBody::Expr),
        stmt.clone()
            .then_ignore(tail)
            .map_with(|s, e: &mut Mx<'a, '_, I>| {
                MatchArmBody::Stmts(e.state().push_stmt_list(&[s]))
            }),
        skip_newlines()
            .ignore_then(statement_list(stmt, peek_terminator(Token::Dedent)))
            .delimited_by(
                skip_newlines().ignore_then(just(Token::Indent)),
                just(Token::Dedent),
            )
            .then_ignore(skip_newlines())
            .map_with(|stmts, e: &mut Mx<'a, '_, I>| {
                MatchArmBody::Stmts(e.state().push_stmt_list(&stmts))
            }),
    ))
}

/// Parse and seal one or more match arms. Direct-arm catch expressions
/// use the same patterns and body forms as ordinary match expressions.
/// `arm_body` is the shared [`match_arm_body_parser`] instance: the
/// body grammar embeds a full statement grammar, so building it once
/// keeps parser construction cheap.
pub(super) fn match_arms_parser<'a, I>(
    arm_body: impl Parser<'a, I, MatchArmBody, PExtra<'a>> + Clone + 'a,
) -> impl Parser<'a, I, MatchArmList, PExtra<'a>> + Clone + 'a
where
    I: ValueInput<'a, Token = Token, Span = SimpleSpan>,
{
    // ---- Patterns ----
    //
    // Direct recursion keeps the positional pattern's self-reference weak.
    let pat = recursive(|pat| {
        let ident = select! { Token::Ident(name) => name }
            .map_with(|name, e: &mut Mx<'a, '_, I>| (name, e.span()));

        // `_` — the wildcard, recognized by name (gate: the identifier
        // must be spelled `_`; the error rides a discarded choice
        // alternative, like the M11 receiver gates).
        let wildcard = ident
            .try_map_with(|(name, span), e: &mut Mx<'a, '_, I>| {
                if e.state().pool.str(name) == "_" {
                    Ok(())
                } else {
                    Err(Rich::custom(span, ParseDiag::ExpectedEnumTypeName))
                }
            })
            .map_with(|_, e: &mut Mx<'a, '_, I>| {
                let span = crate::spans::cspan(e.span());
                e.state().pattern_wildcard(span)
            });

        // Literal values: `-` folds into the int at parse time (the lexer
        // marks `i64::MIN` as `IntLitMin`, grammatical only after `-`).
        let neg_int = just(Token::Sub)
            .ignore_then(choice((
                just(Token::IntLitMin).to(i64::MIN),
                select! { Token::IntLit(n) => n }.map(|n| {
                    n.checked_neg().expect(
                        "lexer emits i64::MIN as IntLitMin, so a plain IntLit always negates",
                    )
                }),
            )))
            .map(LitPattern::Int);
        let lit_value = choice((
            neg_int,
            select! { Token::IntLit(n) => n }.map(LitPattern::Int),
            select! { Token::StrLit(id) => id }.map(LitPattern::Str),
            choice((
                just(Token::True).to(LitPattern::Bool(true)),
                just(Token::False).to(LitPattern::Bool(false)),
            )),
        ));
        let literal = lit_value.map_with(|lit, e: &mut Mx<'a, '_, I>| {
            let span = crate::spans::cspan(e.span());
            e.state().literal_pattern(lit, span)
        });

        // One field of an anonymous pattern: a pun (`q`), `name = ident`
        // (rename/bind), `name = literal` (M12), or `name = _` (wildcard).
        // A field spelled `_` binds nothing; renaming it (`{_ = x}`) is
        // rejected — the M10 rule.
        let field_target = choice((
            ident.map_with(|(name, _), e: &mut Mx<'a, '_, I>| {
                if e.state().pool.str(name) == "_" {
                    PatternFieldKind::Wildcard
                } else {
                    PatternFieldKind::Rename(name)
                }
            }),
            lit_value.map(PatternFieldKind::Literal),
        ));
        let field = ident
            .then(just(Token::Assign).ignore_then(field_target).or_not())
            .try_map_with(|((name, span), target), e: &mut Mx<'a, '_, I>| {
                let pool = &e.state().pool;
                if pool.str(name) == "_" && target.is_some() {
                    return Err(Rich::custom(
                        span,
                        ParseDiag::Message(
                            "wildcard field `_` binds nothing; drop the `= ...`".into(),
                        ),
                    ));
                }
                let kind = match target {
                    None if pool.str(name) == "_" => PatternFieldKind::Wildcard,
                    None => PatternFieldKind::Pun,
                    Some(kind) => kind,
                };
                Ok(PatternField { name, kind })
            });
        let anon = field
            .separated_by(just(Token::Comma))
            .allow_trailing()
            .at_least(1)
            .collect::<Vec<_>>()
            .delimited_by(just(Token::LBrace), just(Token::RBrace))
            .map_with(|fields, e: &mut Mx<'a, '_, I>| {
                let span = crate::spans::cspan(e.span());
                e.state().pattern_anon(&fields, span)
            });

        // Positional pattern: the comma after the first element is
        // mandatory — `(a)` is never a pattern, the same rule as M10.
        let positional = pat
            .clone()
            .then_ignore(just(Token::Comma))
            .then(
                pat.clone()
                    .separated_by(just(Token::Comma))
                    .allow_trailing()
                    .collect::<Vec<_>>(),
            )
            .delimited_by(just(Token::LParen), just(Token::RParen))
            .map_with(|(first, rest), e: &mut Mx<'a, '_, I>| {
                let span = crate::spans::cspan(e.span());
                let mut elems = Vec::with_capacity(rest.len() + 1);
                elems.push(first);
                elems.extend(rest);
                e.state().pattern_positional(&elems, span)
            });

        // Variant patterns. Paren args bind or skip positionally; brace
        // args bind by name (pun, `= ident`, `= _`). A `= literal` target
        // in braces is payload-literal work deferred with nested patterns:
        // diagnosed and recovered as a wildcard so the arm still parses.
        let paren_arg = ident.map_with(|(name, _), e: &mut Mx<'a, '_, I>| {
            let target = if e.state().pool.str(name) == "_" {
                PatternVariantArgTarget::Wildcard
            } else {
                PatternVariantArgTarget::Bind(name)
            };
            PatternVariantArg { name: None, target }
        });
        let paren_args = paren_arg
            .separated_by(just(Token::Comma))
            .allow_trailing()
            .collect::<Vec<_>>()
            .delimited_by(just(Token::LParen), just(Token::RParen))
            .map_with(|args, e: &mut Mx<'a, '_, I>| e.state().variant_pattern_args(true, &args));

        let named_target = choice((
            lit_value.map_with(|_, e: &mut Mx<'a, '_, I>| {
                PatternVariantArgTarget::UnsupportedLiteral(crate::spans::cspan(e.span()))
            }),
            ident.map_with(|(name, _), e: &mut Mx<'a, '_, I>| {
                if e.state().pool.str(name) == "_" {
                    PatternVariantArgTarget::Wildcard
                } else {
                    PatternVariantArgTarget::Bind(name)
                }
            }),
        ));
        let brace_arg = ident
            .then(just(Token::Assign).ignore_then(named_target).or_not())
            .map(|((name, _), target)| {
                // A pun binds the field's own name.
                let target = target.unwrap_or(PatternVariantArgTarget::Bind(name));
                PatternVariantArg {
                    name: Some(name),
                    target,
                }
            });
        let brace_args = brace_arg
            .separated_by(just(Token::Comma))
            .allow_trailing()
            .collect::<Vec<_>>()
            .delimited_by(just(Token::LBrace), just(Token::RBrace))
            .map_with(|args, e: &mut Mx<'a, '_, I>| e.state().variant_pattern_args(false, &args));

        let args = choice((
            paren_args.map_with(|args, e: &mut Mx<'a, '_, I>| (args, Token::LParen, e.span())),
            brace_args.map_with(|args, e: &mut Mx<'a, '_, I>| (args, Token::LBrace, e.span())),
        ))
        .or_not();

        // Every unqualified name uses the same candidate node. Case only
        // selects recovery metadata and the legacy lowercase diagnostic.
        let variant = choice((
            ident
                .then_ignore(just(Token::Dot))
                .then(ident)
                .map(|((enum_name, _), (variant, _))| (Some(enum_name), variant)),
            ident.map(|(name, _)| (None, name)),
        ))
        .then(args)
        .map_with(|((enum_name, variant), args), e: &mut Mx<'a, '_, I>| {
            let unqualified =
                enum_name.is_none() && !errors::is_uppercase_name(variant, &e.state().pool);
            let recovery = if !unqualified {
                CandidateRecovery::None
            } else if args.is_some() {
                CandidateRecovery::RejectedSyntax
            } else {
                CandidateRecovery::UnqualifiedName
            };
            if recovery != CandidateRecovery::RejectedSyntax
                && let Some((payload, _, _)) = args.as_ref()
                && !payload.by_position
            {
                for index in 0..e.state().variant_arg_list(payload.list).len() {
                    let span = match e.state().variant_arg_list(payload.list)[index].target {
                        PatternVariantArgTarget::UnsupportedLiteral(span) => Some(span),
                        _ => None,
                    };
                    if let Some(span) = span {
                        e.emit(Rich::custom(
                            SimpleSpan::new(span.source, span.start..span.end),
                            ParseDiag::Message(
                                "literal field patterns inside variant braces are not supported yet"
                                    .into(),
                            ),
                        ));
                    }
                }
            }
            if recovery == CandidateRecovery::RejectedSyntax {
                let (_, token, args_span) = args.as_ref().expect("rejected payload has args");
                let error = <Rich<'a, Token, SimpleSpan, ParseDiag> as LabelError<
                    'a,
                    I,
                    RichPattern<'a, Token>,
                >>::expected_found(
                    [
                        RichPattern::Token(MaybeRef::Val(Token::Dot)),
                        RichPattern::Token(MaybeRef::Val(Token::Colon)),
                    ],
                    Some(MaybeRef::Val(*token)),
                    SimpleSpan::new(args_span.context, args_span.start..args_span.start + 1),
                );
                e.emit(error);
            }
            let span = crate::spans::cspan(e.span());
            e.state().variant_pattern(
                enum_name,
                variant,
                args.map(|(args, _, _)| args),
                recovery,
                span,
            )
        });

        choice((wildcard, literal, anon, positional, variant)).boxed()
    });

    // ---- Arms ----
    //
    // A whole-arm bare lowercase name (`foo: 1`) is the classic mistake:
    // patterns test shapes, bindings live in payload positions.
    // Diagnose with a did-you-mean variant note and retain the recovery
    // metadata so the rest of the arm still parses.
    let arm_pattern = pat.validate(|pat_id, e: &mut Mx<'a, '_, I>, emitter| {
        let pattern = e.state().pattern(pat_id).kind;
        match pattern {
            PatternKind::Variant { variant, .. }
                if matches!(e.state().pool.str(variant), "Ok" | "Err") => {
                emitter.emit(Rich::custom(
                    e.span(),
                    ParseDiag::Message(
                        "Ok and Err are compiler-internal alternatives, not source patterns; use `catch` to handle error unions".into(),
                    ),
                ));
            }
            PatternKind::Variant {
                variant,
                recovery: CandidateRecovery::UnqualifiedName,
                ..
            } => {
                let name = e.state().pool.str(variant).to_string();
                emitter.emit(Rich::custom(
                    e.span(),
                    ParseDiag::Message(format!(
                        "`{name}` is not a pattern — did you mean a variant pattern like \
                         `Some({name})`? (use `_` to match any value)"
                    )),
                ));
            }
            _ => {}
        }
        pat_id
    });

    let arm_line = arm_pattern
        .then_ignore(just(Token::Colon))
        .then(arm_body)
        .map_with(|(pattern, body), e: &mut Mx<'a, '_, I>| {
            let span = crate::spans::cspan(e.span());
            e.state().match_arm(pattern, body, span)
        });

    // Arm lines mirror `struct_tail_parser`'s field lines: at least
    // one arm, newline-separated, blank lines tolerated, the
    // block-final arm may sit directly against the `Dedent`.
    let arms = skip_newlines()
        .ignore_then(arm_line.repeated().at_least(1).collect::<Vec<_>>())
        .delimited_by(
            skip_newlines().ignore_then(just(Token::Indent)),
            just(Token::Dedent),
        );

    // A match nested as a call argument closes its arm block one line
    // before the call's `)`: the preprocessor emits the arm block's
    // `Dedent` before that line's newline, leaving `<Dedent> <Newline>
    // )`. Absorb the newline run only when a `)` directly follows
    // (verified zero-width via `rewind`); a failed first alternative
    // rewinds (consuming nothing) so statement-position matches keep
    // their line tail.
    let absorb_close_paren_newline = choice((
        skip_newlines().then_ignore(just(Token::RParen).rewind()),
        empty(),
    ));

    arms.then_ignore(absorb_close_paren_newline)
        .map_with(|arms, e: &mut Mx<'a, '_, I>| e.state().push_match_arm_list(&arms))
        .boxed()
}
