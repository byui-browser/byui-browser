//! Typed CSS values from CSS Values and Units Level 4 and CSS Fonts Level 4.
//!
//! The cascade stores declarations as strings. These helpers parse the length
//! forms that layout consumes and compute `font-size` to the absolute value
//! that inheritance must pass to descendants.

/// The initial `font-size` (`medium`) in CSS pixels.
pub const MEDIUM_FONT_SIZE: f32 = 16.0;

/// A unit for a CSS `<length>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LengthUnit {
    /// CSS pixels (`px`).
    Px,
    /// The element's computed font size (`em`).
    Em,
    /// The root element's computed font size (`rem`).
    Rem,
    /// The font's x-height (`ex`), approximated as `0.5em`.
    Ex,
    /// The advance of the font's `0` glyph (`ch`), approximated as `0.5em`.
    Ch,
    /// Inches (`in`), 96 CSS pixels.
    In,
    /// Centimeters (`cm`), 96/2.54 CSS pixels.
    Cm,
    /// Millimeters (`mm`), 1/10 of a centimeter.
    Mm,
    /// Quarter-millimeters (`Q`), 1/40 of a centimeter.
    Q,
    /// Points (`pt`), 1/72 of an inch.
    Pt,
    /// Picas (`pc`), 12 points.
    Pc,
    /// 1% of the viewport width (`vw`).
    Vw,
    /// 1% of the viewport height (`vh`).
    Vh,
    /// 1% of the smaller viewport dimension (`vmin`).
    Vmin,
    /// 1% of the larger viewport dimension (`vmax`).
    Vmax,
}

/// A CSS `<length>`: a number with a unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Length {
    /// The numeric part, which may be negative.
    pub value: f32,
    /// The unit the number is measured in.
    pub unit: LengthUnit,
}

/// The context needed to convert relative lengths to CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LengthContext {
    /// The computed font size in CSS pixels used for `em`, `ex`, and `ch`.
    pub font_size: f32,
    /// The root element's computed font size in CSS pixels used for `rem`.
    pub root_font_size: f32,
    /// The viewport width in CSS pixels used for `vw`, `vmin`, and `vmax`.
    pub viewport_width: f32,
    /// The viewport height in CSS pixels used for `vh`, `vmin`, and `vmax`.
    pub viewport_height: f32,
}

impl Length {
    /// Converts the length to CSS pixels.
    ///
    /// `ex` and `ch` use the `0.5em` fallback that CSS Values 4 §6.1.1
    /// prescribes when glyph measurements are unavailable.
    pub fn to_px(self, context: &LengthContext) -> f32 {
        let cm = 96.0 / 2.54;
        let scale = match self.unit {
            LengthUnit::Px => 1.0,
            LengthUnit::Em => context.font_size,
            LengthUnit::Rem => context.root_font_size,
            LengthUnit::Ex | LengthUnit::Ch => context.font_size * 0.5,
            LengthUnit::In => 96.0,
            LengthUnit::Cm => cm,
            LengthUnit::Mm => cm / 10.0,
            LengthUnit::Q => cm / 40.0,
            LengthUnit::Pt => 96.0 / 72.0,
            LengthUnit::Pc => 16.0,
            LengthUnit::Vw => context.viewport_width / 100.0,
            LengthUnit::Vh => context.viewport_height / 100.0,
            LengthUnit::Vmin => context.viewport_width.min(context.viewport_height) / 100.0,
            LengthUnit::Vmax => context.viewport_width.max(context.viewport_height) / 100.0,
        };
        self.value * scale
    }

    /// Whether the length depends on the viewport size.
    pub fn is_viewport_relative(self) -> bool {
        matches!(
            self.unit,
            LengthUnit::Vw | LengthUnit::Vh | LengthUnit::Vmin | LengthUnit::Vmax
        )
    }
}

/// Parses a CSS `<number>` such as `1`, `-0.5`, `.25`, or `1e2`.
pub fn parse_number(input: &str) -> Option<f32> {
    let input = input.trim();
    let valid = !input.is_empty()
        && input
            .chars()
            .all(|character| character.is_ascii_digit() || "+-.eE".contains(character))
        && input.chars().any(|character| character.is_ascii_digit());
    if !valid {
        return None;
    }
    input.parse::<f32>().ok().filter(|value| value.is_finite())
}

/// Parses a CSS `<length>`.
///
/// Unit names are ASCII case-insensitive. A unitless `0` is accepted as
/// `0px`, as CSS allows. Complex `calc()` expressions are left for the layout
/// value resolver and are not converted by this helper.
pub fn parse_length(input: &str) -> Option<Length> {
    let input = input.trim();
    if input
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("calc("))
        && input.ends_with(')')
    {
        return None;
    }
    let (number, unit) = input.split_at(number_prefix_len(input));
    let value = parse_number(number)?;
    let unit = match unit.to_ascii_lowercase().as_str() {
        "" if value == 0.0 => LengthUnit::Px,
        "px" => LengthUnit::Px,
        "em" => LengthUnit::Em,
        "rem" => LengthUnit::Rem,
        "ex" => LengthUnit::Ex,
        "ch" => LengthUnit::Ch,
        "in" => LengthUnit::In,
        "cm" => LengthUnit::Cm,
        "mm" => LengthUnit::Mm,
        "q" => LengthUnit::Q,
        "pt" => LengthUnit::Pt,
        "pc" => LengthUnit::Pc,
        "vw" => LengthUnit::Vw,
        "vh" => LengthUnit::Vh,
        "vmin" => LengthUnit::Vmin,
        "vmax" => LengthUnit::Vmax,
        _ => return None,
    };
    Some(Length { value, unit })
}

#[allow(dead_code)]
fn parse_calc_length(input: &str) -> Option<Length> {
    let mut expression = input.trim();
    let mut result: Option<Length> = None;
    let mut operation = 1.0_f32;
    while !expression.is_empty() {
        let split = expression
            .char_indices()
            .skip(1)
            .find(|(_, c)| matches!(c, '+' | '-'))
            .map(|(i, _)| i);
        let (term_text, rest) = split
            .map(|i| expression.split_at(i))
            .unwrap_or((expression, ""));
        let term = parse_length(term_text.trim())?;
        result = Some(match result {
            Some(current) if current.unit == term.unit => Length {
                value: current.value + operation * term.value,
                unit: current.unit,
            },
            Some(_) => return None,
            None => Length {
                value: operation * term.value,
                unit: term.unit,
            },
        });
        expression = rest.trim_start();
        if expression.is_empty() {
            break;
        }
        let operator = expression.chars().next()?;
        operation = match operator {
            '+' => 1.0,
            '-' => -1.0,
            _ => return None,
        };
        expression = expression[operator.len_utf8()..].trim_start();
    }
    result
}

/// Returns the byte length of the CSS `<number>` token at the start of `input`.
///
/// An exponent is consumed only when digits follow it, so `1em` splits into
/// `1` and `em` while `1e2px` splits into `1e2` and `px`.
fn number_prefix_len(input: &str) -> usize {
    let bytes = input.as_bytes();
    let digits = |mut index: usize| {
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        index
    };
    let mut index = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    index = digits(index);
    if bytes.get(index) == Some(&b'.') && bytes.get(index + 1).is_some_and(u8::is_ascii_digit) {
        index = digits(index + 1);
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        let mut exponent = index + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        if bytes.get(exponent).is_some_and(u8::is_ascii_digit) {
            index = digits(exponent);
        }
    }
    index
}

/// Parses a CSS `<percentage>` such as `50%` and returns the number before `%`.
pub fn parse_percentage(input: &str) -> Option<f32> {
    parse_number(input.trim().strip_suffix('%')?)
}

/// Computes a `font-size` declaration to an absolute size in CSS pixels.
///
/// `parent_font_size` resolves `em`, `ex`, `ch`, percentages, and the
/// `larger`/`smaller` keywords; `root_font_size` resolves `rem`. Absolute-size
/// keywords use the CSS Fonts 4 §2.5 table for a 16px `medium`. Negative
/// sizes are invalid. The legacy entry point intentionally has no viewport and
/// therefore returns `None` for viewport units.
pub fn compute_font_size(value: &str, parent_font_size: f32, root_font_size: f32) -> Option<f32> {
    compute_font_size_in_context(value, parent_font_size, root_font_size, 0.0, 0.0, false)
}

/// Computes a `font-size` declaration with viewport units enabled.
pub fn compute_font_size_with_context(
    value: &str,
    parent_font_size: f32,
    root_font_size: f32,
    viewport_width: f32,
    viewport_height: f32,
) -> Option<f32> {
    compute_font_size_in_context(
        value,
        parent_font_size,
        root_font_size,
        viewport_width,
        viewport_height,
        true,
    )
}

fn compute_font_size_in_context(
    value: &str,
    parent_font_size: f32,
    root_font_size: f32,
    viewport_width: f32,
    viewport_height: f32,
    allow_viewport: bool,
) -> Option<f32> {
    let value = value.trim();
    let keyword = match value.to_ascii_lowercase().as_str() {
        "xx-small" => Some(MEDIUM_FONT_SIZE * 3.0 / 5.0),
        "x-small" => Some(MEDIUM_FONT_SIZE * 3.0 / 4.0),
        "small" => Some(MEDIUM_FONT_SIZE * 8.0 / 9.0),
        "medium" => Some(MEDIUM_FONT_SIZE),
        "large" => Some(MEDIUM_FONT_SIZE * 6.0 / 5.0),
        "x-large" => Some(MEDIUM_FONT_SIZE * 3.0 / 2.0),
        "xx-large" => Some(MEDIUM_FONT_SIZE * 2.0),
        "xxx-large" => Some(MEDIUM_FONT_SIZE * 3.0),
        "larger" => Some(parent_font_size * 1.2),
        "smaller" => Some(parent_font_size / 1.2),
        _ => None,
    };
    if keyword.is_some() {
        return keyword;
    }
    let size = if let Some(percent) = parse_percentage(value) {
        parent_font_size * percent / 100.0
    } else {
        let length = parse_length(value)?;
        if length.is_viewport_relative() && !allow_viewport {
            return None;
        }
        length.to_px(&LengthContext {
            font_size: parent_font_size,
            root_font_size,
            viewport_width,
            viewport_height,
        })
    };
    (size >= 0.0).then_some(size)
}

/// Resolves CSS length functions into a value the layout crate can consume
/// directly. Same-unit expressions keep their unit.
///
/// Expressions that are not same-unit (`min(1em, 20px)`, `max(1in, 2cm)`,
/// `calc(10px * 2)`, nested `min()`/`clamp()`) are reduced to CSS pixels when
/// every unit is absolute or `px`. Relative (`em`, `vw`, ...) units mixed with
/// other units, and anything involving a percentage, are left for layout,
/// which knows the context ([`parse_calc_expression`]).
pub fn resolve_length_function(input: &str) -> Option<String> {
    let input = input.trim();
    resolve_same_unit_function(input).or_else(|| resolve_absolute_function(input))
}

fn resolve_absolute_function(input: &str) -> Option<String> {
    let lower = input.get(..6).unwrap_or(input).to_ascii_lowercase();
    if !["calc(", "min(", "max(", "clamp("]
        .iter()
        .any(|name| lower.starts_with(name))
    {
        return None;
    }
    let expression = parse_calc(input, None)?;
    if expression.has_percent() {
        return None;
    }
    let px = expression.resolve(0.0);
    px.is_finite().then(|| format_px(px))
}

fn resolve_same_unit_function(input: &str) -> Option<String> {
    for name in ["calc", "min", "max", "clamp"] {
        let Some(inner) = function_inner(input, name) else {
            continue;
        };

        if name == "calc" {
            return calculate_length(inner).map(format_length);
        }

        let arguments = split_function_arguments(inner);
        if (name == "clamp" && arguments.len() != 3) || (name != "clamp" && arguments.len() < 2) {
            return None;
        }

        let lengths: Vec<Length> = arguments
            .iter()
            .map(|argument| parse_length(argument))
            .collect::<Option<_>>()?;
        let unit = lengths.first()?.unit;
        if lengths.iter().any(|length| length.unit != unit) {
            return None;
        }

        let value = match name {
            "min" => lengths.iter().map(|length| length.value).reduce(f32::min)?,
            "max" => lengths.iter().map(|length| length.value).reduce(f32::max)?,
            "clamp" => lengths[1].value.clamp(lengths[0].value, lengths[2].value),
            _ => unreachable!(),
        };

        return Some(format_length(Length { value, unit }));
    }

    None
}

fn function_inner<'a>(input: &'a str, name: &str) -> Option<&'a str> {
    let prefix = format!("{name}(");
    if input.len() <= prefix.len()
        || !input.get(..prefix.len())?.eq_ignore_ascii_case(&prefix)
        || !input.ends_with(')')
    {
        return None;
    }
    Some(&input[prefix.len()..input.len() - 1])
}

fn split_function_arguments(input: &str) -> Vec<&str> {
    let mut arguments = Vec::new();
    let mut depth: usize = 0;
    let mut start = 0;

    for (index, character) in input.char_indices() {
        match character {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                arguments.push(input[start..index].trim());
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }

    arguments.push(input[start..].trim());
    arguments
}

fn calculate_length(input: &str) -> Option<Length> {
    let mut expression = input.trim();
    let mut result: Option<Length> = None;
    let mut operation = 1.0;

    while !expression.is_empty() {
        let split = expression
            .char_indices()
            .skip(1)
            .find(|(_, character)| matches!(character, '+' | '-'))
            .map(|(index, _)| index);
        let (term_text, rest) = split
            .map(|index| expression.split_at(index))
            .unwrap_or((expression, ""));
        let term = parse_length(term_text.trim())?;

        result = Some(match result {
            Some(current) if current.unit == term.unit => Length {
                value: current.value + operation * term.value,
                unit: current.unit,
            },
            Some(_) => return None,
            None => Length {
                value: operation * term.value,
                unit: term.unit,
            },
        });

        expression = rest.trim_start();
        if expression.is_empty() {
            break;
        }
        let operator = expression.chars().next()?;
        operation = match operator {
            '+' => 1.0,
            '-' => -1.0,
            _ => return None,
        };
        expression = expression[operator.len_utf8()..].trim_start();
    }

    result
}

fn format_length(length: Length) -> String {
    let unit = match length.unit {
        LengthUnit::Px => "px",
        LengthUnit::Em => "em",
        LengthUnit::Rem => "rem",
        LengthUnit::Ex => "ex",
        LengthUnit::Ch => "ch",
        LengthUnit::In => "in",
        LengthUnit::Cm => "cm",
        LengthUnit::Mm => "mm",
        LengthUnit::Q => "Q",
        LengthUnit::Pt => "pt",
        LengthUnit::Pc => "pc",
        LengthUnit::Vw => "vw",
        LengthUnit::Vh => "vh",
        LengthUnit::Vmin => "vmin",
        LengthUnit::Vmax => "vmax",
    };
    format!("{}{}", format_number(length.value), unit)
}

/// Formats a CSS-pixel length as CSS text, for example `21.44px`.
pub fn format_px(value: f32) -> String {
    format!("{}px", format_number(value))
}

fn format_number(value: f32) -> String {
    let rounded = (value * 10_000.0).round() / 10_000.0;
    format!("{rounded}")
}

/// A parsed `calc()`, `min()`, `max()` or `clamp()` length-percentage whose
/// value may depend on a percentage basis known only at layout time
/// (CSS Values 4 §10).
///
/// All lengths are already converted to CSS pixels. Evaluate with
/// [`CalcExpr::resolve`].
#[derive(Debug, Clone, PartialEq)]
pub enum CalcExpr {
    /// `px + percent% of the basis`.
    Linear {
        /// The length part, in CSS pixels.
        px: f32,
        /// The percentage part, in percent (50.0 means 50%).
        percent: f32,
    },
    /// The sum `left + sign * right`; `sign` is `1.0` or `-1.0`.
    Sum {
        /// The left operand.
        left: Box<CalcExpr>,
        /// The sign applied to `right`.
        sign: f32,
        /// The right operand.
        right: Box<CalcExpr>,
    },
    /// The operand multiplied by a plain number.
    Scale(Box<CalcExpr>, f32),
    /// The smallest of the arguments (`min()`); never empty.
    Min(Vec<CalcExpr>),
    /// The largest of the arguments (`max()`); never empty.
    Max(Vec<CalcExpr>),
    /// `clamp(min, value, max)`: `value` limited to `[min, max]`, with `min`
    /// winning when the bounds cross.
    Clamp(Box<[CalcExpr; 3]>),
}

impl CalcExpr {
    /// Evaluates the expression in CSS pixels, where `basis` is the length
    /// that `100%` refers to.
    pub fn resolve(&self, basis: f32) -> f32 {
        match self {
            Self::Linear { px, percent } => px + basis * percent / 100.0,
            Self::Sum { left, sign, right } => left.resolve(basis) + sign * right.resolve(basis),
            Self::Scale(inner, factor) => inner.resolve(basis) * factor,
            Self::Min(arguments) => arguments
                .iter()
                .map(|argument| argument.resolve(basis))
                .fold(f32::INFINITY, f32::min),
            Self::Max(arguments) => arguments
                .iter()
                .map(|argument| argument.resolve(basis))
                .fold(f32::NEG_INFINITY, f32::max),
            Self::Clamp(parts) => {
                let (lower, value, upper) = (
                    parts[0].resolve(basis),
                    parts[1].resolve(basis),
                    parts[2].resolve(basis),
                );
                value.min(upper).max(lower)
            }
        }
    }

    /// Whether any percentage appears in the expression, meaning the value
    /// depends on the basis.
    pub fn has_percent(&self) -> bool {
        match self {
            Self::Linear { percent, .. } => *percent != 0.0,
            Self::Sum { left, right, .. } => left.has_percent() || right.has_percent(),
            Self::Scale(inner, _) => inner.has_percent(),
            Self::Min(arguments) | Self::Max(arguments) => {
                arguments.iter().any(CalcExpr::has_percent)
            }
            Self::Clamp(parts) => parts.iter().any(CalcExpr::has_percent),
        }
    }

    /// The `(px, percent)` pair when the expression is a plain
    /// `px + percent%` sum.
    pub fn as_linear(&self) -> Option<(f32, f32)> {
        match self {
            Self::Linear { px, percent } => Some((*px, *percent)),
            _ => None,
        }
    }
}

/// Parses a length-percentage `calc()`, `min()`, `max()` or `clamp()`
/// expression (or a bare length or percentage) into a [`CalcExpr`].
///
/// Supports `+`, `-`, `*`, `/`, parentheses, nested `calc()`, and nested
/// `min()`/`max()`/`clamp()` whose arguments are arbitrary sums, combining
/// lengths of any unit, percentages, and numbers. Lengths are converted to CSS
/// pixels with `context`. Returns `None` for invalid expressions or ones that
/// do not reduce to a length-percentage (`calc(2px * 3px)`, `min()`,
/// `clamp(1px, 2px)`, a plain number).
///
/// Limitation: `min()`/`max()`/`clamp()` arguments must be all lengths (or
/// percentages) or all numbers; a bare `0` is not accepted as a length there.
pub fn parse_calc_expression(input: &str, context: &LengthContext) -> Option<CalcExpr> {
    parse_calc(input, Some(context))
}

/// Parses like [`parse_calc_expression`]; with no `context`, only `px` and
/// absolute units are accepted.
fn parse_calc(input: &str, context: Option<&LengthContext>) -> Option<CalcExpr> {
    let mut parser = CalcParser {
        input: input.trim().as_bytes(),
        position: 0,
        context,
    };
    let value = parser.sum()?;
    parser.skip_whitespace();
    if parser.position != parser.input.len() {
        return None;
    }
    match value {
        CalcValue::Length(expr) => Some(expr),
        // `0` alone is a valid length.
        CalcValue::Number(0.0) => Some(CalcExpr::Linear {
            px: 0.0,
            percent: 0.0,
        }),
        CalcValue::Number(_) => None,
    }
}

/// Parses `calc(...)` (or a bare length or percentage) that reduces to
/// `px + percent% × basis`, returning `(px, percent)`.
///
/// Expressions using `min()`, `max()` or `clamp()` with percentages do not
/// reduce this way and return `None`; use [`parse_calc_expression`] for them.
pub fn parse_calc_length_percentage(input: &str, context: &LengthContext) -> Option<(f32, f32)> {
    parse_calc_expression(input, context)?.as_linear()
}

/// An intermediate `calc()` result.
#[derive(Debug, Clone)]
enum CalcValue {
    Number(f32),
    Length(CalcExpr),
}

impl CalcValue {
    fn linear(px: f32, percent: f32) -> Self {
        Self::Length(CalcExpr::Linear { px, percent })
    }
}

/// Combines two lengths, folding the pair into `Linear` when both are.
fn add_lengths(left: CalcExpr, sign: f32, right: CalcExpr) -> CalcExpr {
    match (&left, &right) {
        (
            CalcExpr::Linear { px, percent },
            CalcExpr::Linear {
                px: right_px,
                percent: right_percent,
            },
        ) => CalcExpr::Linear {
            px: px + sign * right_px,
            percent: percent + sign * right_percent,
        },
        _ => CalcExpr::Sum {
            left: Box::new(left),
            sign,
            right: Box::new(right),
        },
    }
}

fn scale_length(expr: CalcExpr, factor: f32) -> CalcExpr {
    match expr {
        CalcExpr::Linear { px, percent } => CalcExpr::Linear {
            px: px * factor,
            percent: percent * factor,
        },
        other => CalcExpr::Scale(Box::new(other), factor),
    }
}

struct CalcParser<'a> {
    input: &'a [u8],
    position: usize,
    context: Option<&'a LengthContext>,
}

impl CalcParser<'_> {
    fn skip_whitespace(&mut self) {
        while self
            .input
            .get(self.position)
            .is_some_and(u8::is_ascii_whitespace)
        {
            self.position += 1;
        }
    }

    /// `product (('+' | '-') product)*`
    fn sum(&mut self) -> Option<CalcValue> {
        let mut value = self.product()?;
        loop {
            self.skip_whitespace();
            let sign = match self.input.get(self.position) {
                Some(b'+') => 1.0,
                Some(b'-') => -1.0,
                _ => return Some(value),
            };
            self.position += 1;
            let right = self.product()?;
            value = match (value, right) {
                (CalcValue::Number(a), CalcValue::Number(b)) => CalcValue::Number(a + sign * b),
                (CalcValue::Length(a), CalcValue::Length(b)) => {
                    CalcValue::Length(add_lengths(a, sign, b))
                }
                // Numbers and lengths cannot be added (except a literal 0).
                (CalcValue::Length(a), CalcValue::Number(0.0))
                | (CalcValue::Number(0.0), CalcValue::Length(a)) => CalcValue::Length(a),
                _ => return None,
            };
        }
    }

    /// `unit (('*' | '/') unit)*`
    fn product(&mut self) -> Option<CalcValue> {
        let mut value = self.unit()?;
        loop {
            self.skip_whitespace();
            let multiply = match self.input.get(self.position) {
                Some(b'*') => true,
                Some(b'/') => false,
                _ => return Some(value),
            };
            self.position += 1;
            let right = self.unit()?;
            value = match (value, right, multiply) {
                (CalcValue::Number(a), CalcValue::Number(b), true) => CalcValue::Number(a * b),
                (CalcValue::Number(a), CalcValue::Number(b), false) if b != 0.0 => {
                    CalcValue::Number(a / b)
                }
                (CalcValue::Length(a), CalcValue::Number(factor), true)
                | (CalcValue::Number(factor), CalcValue::Length(a), true) => {
                    CalcValue::Length(scale_length(a, factor))
                }
                (CalcValue::Length(a), CalcValue::Number(divisor), false) if divisor != 0.0 => {
                    CalcValue::Length(scale_length(a, 1.0 / divisor))
                }
                _ => return None,
            };
        }
    }

    /// Parses `sum (',' sum)*` after a function's `(`, through the `)`.
    fn arguments(&mut self) -> Option<Vec<CalcValue>> {
        let mut arguments = Vec::new();
        loop {
            arguments.push(self.sum()?);
            self.skip_whitespace();
            let byte = *self.input.get(self.position)?;
            self.position += 1;
            match byte {
                b',' => {}
                b')' => return Some(arguments),
                _ => return None,
            }
        }
    }

    /// A number, length, percentage, `( sum )`, nested `calc( sum )`, or a
    /// `min()`/`max()`/`clamp()` call.
    fn unit(&mut self) -> Option<CalcValue> {
        self.skip_whitespace();
        let rest = &self.input[self.position..];
        let starts =
            |name: &[u8]| rest.len() >= name.len() && rest[..name.len()].eq_ignore_ascii_case(name);
        if starts(b"min(") || starts(b"max(") || starts(b"clamp(") {
            let name_length = rest.iter().position(|byte| *byte == b'(')? + 1;
            let name = rest[..name_length - 1].to_ascii_lowercase();
            self.position += name_length;
            let arguments = self.arguments()?;
            return Self::combine(&name, arguments);
        }
        let open = if rest.first() == Some(&b'(') {
            1
        } else if starts(b"calc(") {
            5
        } else {
            0
        };
        if open > 0 {
            self.position += open;
            let value = self.sum()?;
            self.skip_whitespace();
            if self.input.get(self.position) != Some(&b')') {
                return None;
            }
            self.position += 1;
            return Some(value);
        }
        // A signed number with an optional fraction and exponent, then an
        // optional unit or `%`.
        let start = self.position;
        let mut end = start;
        if matches!(self.input.get(end), Some(b'+' | b'-')) {
            end += 1;
        }
        let digits_start = end;
        while self
            .input
            .get(end)
            .is_some_and(|byte| byte.is_ascii_digit() || *byte == b'.')
        {
            end += 1;
        }
        if end == digits_start {
            return None;
        }
        if matches!(self.input.get(end), Some(b'e' | b'E'))
            && self
                .input
                .get(end + 1)
                .is_some_and(|byte| byte.is_ascii_digit() || matches!(byte, b'+' | b'-'))
        {
            end += 2;
            while self.input.get(end).is_some_and(u8::is_ascii_digit) {
                end += 1;
            }
        }
        let number_end = end;
        while self.input.get(end).is_some_and(u8::is_ascii_alphabetic) {
            end += 1;
        }
        let percent = number_end == end && self.input.get(end) == Some(&b'%');
        if percent {
            end += 1;
        }
        self.position = end;
        let text = std::str::from_utf8(&self.input[start..end]).ok()?;
        let number: f32 = std::str::from_utf8(&self.input[start..number_end])
            .ok()?
            .parse()
            .ok()?;
        if percent {
            return Some(CalcValue::linear(0.0, number));
        }
        if number_end == end {
            return Some(CalcValue::Number(number));
        }
        let length = parse_length(text)?;
        let px = match self.context {
            Some(context) => length.to_px(context),
            // Without a context only absolute units can be resolved.
            None if matches!(
                length.unit,
                LengthUnit::Px
                    | LengthUnit::In
                    | LengthUnit::Cm
                    | LengthUnit::Mm
                    | LengthUnit::Q
                    | LengthUnit::Pt
                    | LengthUnit::Pc
            ) =>
            {
                length.to_px(&LengthContext {
                    font_size: 0.0,
                    root_font_size: 0.0,
                    viewport_width: 0.0,
                    viewport_height: 0.0,
                })
            }
            None => return None,
        };
        Some(CalcValue::linear(px, 0.0))
    }

    /// Builds `min()`, `max()` or `clamp()` from parsed arguments, which
    /// must be all numbers or all lengths.
    fn combine(name: &[u8], arguments: Vec<CalcValue>) -> Option<CalcValue> {
        if arguments.is_empty() || (name == b"clamp" && arguments.len() != 3) {
            return None;
        }
        if arguments.iter().all(|a| matches!(a, CalcValue::Number(_))) {
            let numbers: Vec<f32> = arguments
                .iter()
                .filter_map(|a| match a {
                    CalcValue::Number(n) => Some(*n),
                    CalcValue::Length(_) => None,
                })
                .collect();
            return Some(CalcValue::Number(match name {
                b"min" => numbers.iter().copied().fold(f32::INFINITY, f32::min),
                b"max" => numbers.iter().copied().fold(f32::NEG_INFINITY, f32::max),
                _ => numbers[1].min(numbers[2]).max(numbers[0]),
            }));
        }
        let mut lengths: Vec<CalcExpr> = arguments
            .into_iter()
            .map(|argument| match argument {
                CalcValue::Length(expr) => Some(expr),
                CalcValue::Number(_) => None,
            })
            .collect::<Option<_>>()?;
        let expr = match name {
            b"min" => CalcExpr::Min(lengths),
            b"max" => CalcExpr::Max(lengths),
            _ => {
                let upper = lengths.pop()?;
                let value = lengths.pop()?;
                let lower = lengths.pop()?;
                CalcExpr::Clamp(Box::new([lower, value, upper]))
            }
        };
        // Without percentages the result is a plain length.
        Some(if expr.has_percent() {
            CalcValue::Length(expr)
        } else {
            CalcValue::linear(expr.resolve(0.0), 0.0)
        })
    }
}

#[cfg(test)]
mod calc_tests {
    use super::*;

    fn context() -> LengthContext {
        LengthContext {
            font_size: 20.0,
            root_font_size: 16.0,
            viewport_width: 1000.0,
            viewport_height: 800.0,
        }
    }

    fn calc(input: &str) -> Option<(f32, f32)> {
        parse_calc_length_percentage(input, &context())
    }

    #[test]
    fn calc_mixes_lengths_and_percentages() {
        assert_eq!(calc("calc(100% - 560px)"), Some((-560.0, 100.0)));
        assert_eq!(
            calc("calc(1em + 2rem - 10vw)"),
            Some((20.0 + 32.0 - 100.0, 0.0))
        );
        assert_eq!(calc("calc((100% - 20px) / 2)"), Some((-10.0, 50.0)));
        assert_eq!(calc("calc(2 * (50% + 4px))"), Some((8.0, 100.0)));
        assert_eq!(calc("calc(calc(10px * 3) + -5px)"), Some((25.0, 0.0)));
        assert_eq!(calc("calc(1.5e1px)"), Some((15.0, 0.0)));
        assert_eq!(calc("25%"), Some((0.0, 25.0)));
        assert_eq!(calc("0"), Some((0.0, 0.0)));
    }

    #[test]
    fn min_max_clamp_mix_units_and_nest() {
        // viewport 1000 wide, font 20, root 16.
        assert_eq!(calc("min(68vw, 494px)"), Some((494.0, 0.0)));
        assert_eq!(calc("max(88px, 0px + 16px)"), Some((88.0, 0.0)));
        assert_eq!(calc("min(1em, 20px, 2rem)"), Some((20.0, 0.0)));
        assert_eq!(calc("clamp(10px, 5vw, 1in)"), Some((50.0, 0.0)));
        assert_eq!(calc("calc(min(10px, 2em) * 2 + 1px)"), Some((21.0, 0.0)));
        assert_eq!(
            calc("max(1px, min(5px, clamp(2px, 9px, 4px)))"),
            Some((4.0, 0.0))
        );
        assert_eq!(calc("MIN(3px, 2px)"), Some((2.0, 0.0)));
        assert_eq!(calc("min(2 * 3, 5) * 1px"), Some((5.0, 0.0)));
    }

    #[test]
    fn min_max_clamp_with_percentages_resolve_against_a_basis() {
        let expr = |input: &str| parse_calc_expression(input, &context()).unwrap();
        let min = expr("min(50%, 300px)");
        assert_eq!(min.as_linear(), None);
        assert!(min.has_percent());
        assert_eq!(min.resolve(800.0), 300.0);
        assert_eq!(min.resolve(400.0), 200.0);
        let clamp = expr("clamp(100px, 50%, 200px)");
        assert_eq!(clamp.resolve(100.0), 100.0);
        assert_eq!(clamp.resolve(300.0), 150.0);
        assert_eq!(clamp.resolve(1000.0), 200.0);
        let nested = expr("calc(100% - max(10%, 1em + 4px) * 2)");
        assert_eq!(nested.resolve(100.0), 100.0 - 24.0 * 2.0);
        assert_eq!(nested.resolve(1000.0), 1000.0 - 100.0 * 2.0);
        assert_eq!(expr("max(10px, 5%) / 2").resolve(1000.0), 25.0);
        // Percent-free results fold to a plain length.
        assert_eq!(expr("max(1px, 2px)").as_linear(), Some((2.0, 0.0)));
        assert_eq!(calc("min(50%, 300px)"), None);
    }

    #[test]
    fn min_max_clamp_reject_invalid_arguments() {
        for input in [
            "min()",
            "max()",
            "min(1px,)",
            "clamp(1px, 2px)",
            "clamp(1px, 2px, 3px, 4px)",
            "min(1px, 2)",
            "min(1px * 2px, 3px)",
            "max(1px 2px)",
            "min(1px, 2px",
            "clamp(1px, 2px, 3px) 4px",
        ] {
            assert_eq!(calc(input), None, "{input}");
        }
    }

    #[test]
    fn length_functions_resolve_without_context_when_absolute() {
        let resolve = resolve_length_function;
        assert_eq!(resolve("min(1in, 50px)").as_deref(), Some("50px"));
        assert_eq!(resolve("max(10px, 2 * 8px)").as_deref(), Some("16px"));
        assert_eq!(resolve("calc(10px * 2)").as_deref(), Some("20px"));
        assert_eq!(
            resolve("clamp(1px, min(9px, 5px), 4px)").as_deref(),
            Some("4px")
        );
        // Same-unit results keep their unit; relative or percent mixes wait for layout.
        assert_eq!(resolve("min(1em, 2em)").as_deref(), Some("1em"));
        assert_eq!(resolve("min(1em, 20px)"), None);
        assert_eq!(resolve("min(68vw, 494px)"), None);
        assert_eq!(resolve("min(50%, 300px)"), None);
        assert_eq!(resolve("min()"), None);
    }

    #[test]
    fn calc_rejects_invalid_and_non_length_results() {
        assert_eq!(calc("calc(2px * 3px)"), None);
        assert_eq!(calc("calc(10px / 0)"), None);
        assert_eq!(calc("calc(1 + 2)"), None);
        assert_eq!(calc("calc(10px + 2)"), None);
        assert_eq!(calc("calc(10px"), None);
        assert_eq!(calc("calc(10px) extra"), None);
        assert_eq!(calc("auto"), None);
    }
}
