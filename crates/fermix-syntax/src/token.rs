//! Token definitions for Fermix v0.1.

use crate::span::Span;

/// A single lexical token with its exact source [`Span`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    /// Creates a new token.
    #[inline]
    pub const fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// All lexical token kinds in Fermix v0.1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    // Identifiers & literals
    Ident(String),
    IntLit(String),
    FloatLit(String),
    CharLit(char),
    StringLit(String),

    // Reserved keywords
    KwAbi,
    KwAs,
    KwBreak,
    KwCatch,
    KwComptime,
    KwConst,
    KwContinue,
    KwDefer,
    KwElse,
    KwEnsures,
    KwEnum,
    KwExport,
    KwExtern,
    KwFail,
    KwFalse,
    KwFn,
    KwFor,
    KwFrozen,
    KwIf,
    KwImpl,
    KwImport,
    KwIn,
    KwInout,
    KwInterface,
    KwInvariant,
    KwLet,
    KwLoop,
    KwMatch,
    KwModule,
    KwParallel,
    KwPub,
    KwRaw,
    KwRequires,
    KwResilient,
    KwReturn,
    KwSink,
    KwStatic,
    KwStruct,
    KwSubscript,
    KwTrue,
    KwType,
    KwUsing,
    KwVar,
    KwWhere,
    KwWhile,
    KwWith,
    KwYield,

    // Delimiters
    LParen,   // (
    RParen,   // )
    LBrace,   // {
    RBrace,   // }
    LBracket, // [
    RBracket, // ]

    // Punctuation & operators
    Comma,     // ,
    Semi,      // ;
    Colon,     // :
    Dot,       // .
    DotDot,    // ..
    DotDotEq,  // ..=
    Arrow,     // ->
    FatArrow,  // =>
    Question,  // ?
    At,        // @
    Plus,      // +
    Minus,     // -
    Star,      // *
    Slash,     // /
    Percent,   // %
    Bang,      // !
    Tilde,     // ~
    Amp,       // &
    AmpAmp,    // &&
    Pipe,      // |
    PipePipe,  // ||
    Caret,     // ^
    Shl,       // <<
    Shr,       // >>
    Eq,        // =
    EqEq,      // ==
    BangEq,    // !=
    Lt,        // <
    LtEq,      // <=
    Gt,        // >
    GtEq,      // >=
    PlusEq,    // +=
    MinusEq,   // -=
    StarEq,    // *=
    SlashEq,   // /=
    PercentEq, // %=
    AmpEq,     // &=
    PipeEq,    // |=
    CaretEq,   // ^=
    ShlEq,     // <<=
    ShrEq,     // >>=

    // Special
    Eof,
    Error,
}

impl TokenKind {
    /// Looks up a reserved keyword from an identifier lexeme.
    pub fn from_keyword(word: &str) -> Option<Self> {
        Some(match word {
            "abi" => Self::KwAbi,
            "as" => Self::KwAs,
            "break" => Self::KwBreak,
            "catch" => Self::KwCatch,
            "comptime" => Self::KwComptime,
            "const" => Self::KwConst,
            "continue" => Self::KwContinue,
            "defer" => Self::KwDefer,
            "else" => Self::KwElse,
            "ensures" => Self::KwEnsures,
            "enum" => Self::KwEnum,
            "export" => Self::KwExport,
            "extern" => Self::KwExtern,
            "fail" => Self::KwFail,
            "false" => Self::KwFalse,
            "fn" => Self::KwFn,
            "for" => Self::KwFor,
            "frozen" => Self::KwFrozen,
            "if" => Self::KwIf,
            "impl" => Self::KwImpl,
            "import" => Self::KwImport,
            "in" => Self::KwIn,
            "inout" => Self::KwInout,
            "interface" => Self::KwInterface,
            "invariant" => Self::KwInvariant,
            "let" => Self::KwLet,
            "loop" => Self::KwLoop,
            "match" => Self::KwMatch,
            "module" => Self::KwModule,
            "parallel" => Self::KwParallel,
            "pub" => Self::KwPub,
            "raw" => Self::KwRaw,
            "requires" => Self::KwRequires,
            "resilient" => Self::KwResilient,
            "return" => Self::KwReturn,
            "sink" => Self::KwSink,
            "static" => Self::KwStatic,
            "struct" => Self::KwStruct,
            "subscript" => Self::KwSubscript,
            "true" => Self::KwTrue,
            "type" => Self::KwType,
            "using" => Self::KwUsing,
            "var" => Self::KwVar,
            "where" => Self::KwWhere,
            "while" => Self::KwWhile,
            "with" => Self::KwWith,
            "yield" => Self::KwYield,
            _ => return None,
        })
    }

    /// Returns a human-readable description of this token kind for diagnostics.
    pub fn describe(&self) -> &'static str {
        match self {
            Self::Ident(_) => "identifier",
            Self::IntLit(_) => "integer literal",
            Self::FloatLit(_) => "float literal",
            Self::CharLit(_) => "character literal",
            Self::StringLit(_) => "string literal",
            Self::KwAbi => "`abi`",
            Self::KwAs => "`as`",
            Self::KwBreak => "`break`",
            Self::KwCatch => "`catch`",
            Self::KwComptime => "`comptime`",
            Self::KwConst => "`const`",
            Self::KwContinue => "`continue`",
            Self::KwDefer => "`defer`",
            Self::KwElse => "`else`",
            Self::KwEnsures => "`ensures`",
            Self::KwEnum => "`enum`",
            Self::KwExport => "`export`",
            Self::KwExtern => "`extern`",
            Self::KwFail => "`fail`",
            Self::KwFalse => "`false`",
            Self::KwFn => "`fn`",
            Self::KwFor => "`for`",
            Self::KwFrozen => "`frozen`",
            Self::KwIf => "`if`",
            Self::KwImpl => "`impl`",
            Self::KwImport => "`import`",
            Self::KwIn => "`in`",
            Self::KwInout => "`inout`",
            Self::KwInterface => "`interface`",
            Self::KwInvariant => "`invariant`",
            Self::KwLet => "`let`",
            Self::KwLoop => "`loop`",
            Self::KwMatch => "`match`",
            Self::KwModule => "`module`",
            Self::KwParallel => "`parallel`",
            Self::KwPub => "`pub`",
            Self::KwRaw => "`raw`",
            Self::KwRequires => "`requires`",
            Self::KwResilient => "`resilient`",
            Self::KwReturn => "`return`",
            Self::KwSink => "`sink`",
            Self::KwStatic => "`static`",
            Self::KwStruct => "`struct`",
            Self::KwSubscript => "`subscript`",
            Self::KwTrue => "`true`",
            Self::KwType => "`type`",
            Self::KwUsing => "`using`",
            Self::KwVar => "`var`",
            Self::KwWhere => "`where`",
            Self::KwWhile => "`while`",
            Self::KwWith => "`with`",
            Self::KwYield => "`yield`",
            Self::LParen => "`(`",
            Self::RParen => "`)`",
            Self::LBrace => "`{`",
            Self::RBrace => "`}`",
            Self::LBracket => "`[`",
            Self::RBracket => "`]`",
            Self::Comma => "`,`",
            Self::Semi => "`;`",
            Self::Colon => "`:`",
            Self::Dot => "`.`",
            Self::DotDot => "`..`",
            Self::DotDotEq => "`..=`",
            Self::Arrow => "`->`",
            Self::FatArrow => "`=>`",
            Self::Question => "`?`",
            Self::At => "`@`",
            Self::Plus => "`+`",
            Self::Minus => "`-`",
            Self::Star => "`*`",
            Self::Slash => "`/`",
            Self::Percent => "`%`",
            Self::Bang => "`!`",
            Self::Tilde => "`~`",
            Self::Amp => "`&`",
            Self::AmpAmp => "`&&`",
            Self::Pipe => "`|`",
            Self::PipePipe => "`||`",
            Self::Caret => "`^`",
            Self::Shl => "`<<`",
            Self::Shr => "`>>`",
            Self::Eq => "`=`",
            Self::EqEq => "`==`",
            Self::BangEq => "`!=`",
            Self::Lt => "`<`",
            Self::LtEq => "`<=`",
            Self::Gt => "`>`",
            Self::GtEq => "`>=`",
            Self::PlusEq => "`+=`",
            Self::MinusEq => "`-=`",
            Self::StarEq => "`*=`",
            Self::SlashEq => "`/=`",
            Self::PercentEq => "`%=`",
            Self::AmpEq => "`&=`",
            Self::PipeEq => "`|=`",
            Self::CaretEq => "`^=`",
            Self::ShlEq => "`<<=`",
            Self::ShrEq => "`>>=`",
            Self::Eof => "end of file",
            Self::Error => "invalid token",
        }
    }
}
