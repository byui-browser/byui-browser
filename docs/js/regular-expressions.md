# Regular expressions

The source parser recognizes regular-expression literals where an operand is
expected, and treats `/` and `/=` after an operand as arithmetic operators.
It preserves escapes and character classes while scanning the literal, then
resumes ordinary JavaScript tokenization after the closing slash and flags.
This also prevents quotes and comment markers inside a pattern from consuming
subsequent JavaScript. Token-level parser users must supply `Token::RegExp`;
`lexer::tokenize` alone does not select the regular-expression lexical goal.

Both execution engines create a fresh regular-expression object on every
literal evaluation. The VM's `NewRegExp` instruction stores pattern and flag
constant indices, rather than sharing a mutable object in the constant pool.
Objects hold immutable compiled pattern data in an internal slot; scripts
cannot forge the slot by copying public properties. Each object owns its
writable `lastIndex`, measured in UTF-16 code units.

## Supported API

- `/pattern/flags`, `RegExp(pattern, flags)`, and `new RegExp(pattern, flags)`.
  Calling `RegExp` with a regex and no flags returns that object; construction
  clones it and starts at `lastIndex = 0`.
- Flags `d`, `g`, `i`, `m`, `s`, `u`, `v`, `y`, with canonical ordering in
  `.flags`. Duplicate and unknown flags, and `u` together with `v`, are
  errors. The `u` and `v` flags have the limitations below.
- `exec(string)` returns `null` or an array with captures, `index`, `input`,
  `groups`, and (with `d`) `indices` including named-group ranges. Unmatched
  captures are `undefined`. `test(string)` returns a boolean.
- `source`, `flags`, `global`, `ignoreCase`, `multiline`, `dotAll`, `unicode`,
  `unicodeSets`, `sticky`, `hasIndices`, and `toString()`.
- `compile(pattern, flags)` recompiles a regex in place, resets `lastIndex`,
  and returns it. Passing flags together with a regex pattern is a `TypeError`.
- Global and sticky execution reads and updates `lastIndex`; failure resets
  it to zero. Ordinary execution ignores it. Empty `exec` matches do not
  advance it, as in JavaScript.
- String `match`, `matchAll`, `replace`, `replaceAll`, `search`, and `split`.
  Global matching and replacement advance past empty matches. Search and split
  preserve the supplied regex's `lastIndex`. `matchAll` and `replaceAll`
  throw a `TypeError` for a regex without the `g` flag.
- `matchAll` returns an iterator whose `next()` yields `exec`-style results.
  It works with `for...of` (bytecode engine) and spread (`[...iterator]`),
  which now accepts any object with a `Symbol.iterator` method. It matches a
  copy of the regex, so the original's `lastIndex` is unchanged.
- Plain-string `replace` and `replaceAll` patterns support replacement
  functions and the same `$` substitutions. An empty `replaceAll` pattern
  matches before every character and at the end.
- `Symbol.match`, `Symbol.matchAll`, `Symbol.replace`, `Symbol.search`, and
  `Symbol.split` exist, `RegExp.prototype` implements each, and the string
  methods dispatch through an argument's method, so any object can act as a
  pattern.
- Regex methods follow ECMAScript's `RegExpExec`: a script-defined `exec`
  (on an instance or on `RegExp.prototype`) is called by `test`, `match`,
  `matchAll`, `replace`, `replaceAll`, and `search`, and its result object
  supplies `0`, `index`, captures, and `groups`.
- Legacy statics `RegExp.$1`–`$9`, `input` (`$_`), `lastMatch` (`$&`),
  `lastParen` (`$+`), `leftContext` (`` $` ``), and `rightContext` (`$'`)
  read the most recent successful match, including inside replacement
  callbacks. They are read-only.
- Replacement strings support `$$`, `$&`, prefix/suffix substitutions,
  `$1`–`$99`, and `$<name>`. Replacement functions receive the whole match,
  captures, UTF-16 offset, input, and named groups when present.
- Split includes captured delimiters, accepts a limit, and handles empty
  patterns without adding artificial leading/trailing empty elements.

Patterns support the backend's common grouping, alternation, quantifiers,
character classes, captures, named groups, backreferences, and lookarounds.
The adapter explicitly translates JavaScript's ASCII digit/word classes,
whitespace, word boundaries, control escapes, dot, and line anchors. Backend
extensions such as atomic groups, inline flag groups, and possessive
quantifiers are rejected, and escapes the backend gives other meanings (such
as `\<`) are passed as literal characters.

- Backreferences to a group that has not matched (including forward
  references and references from inside the group) match the empty string,
  as in JavaScript.
- `\uXXXX`, including a `\uXXXX\uXXXX` surrogate pair, is one character;
  with `u` or `v`, so is `\u{X...}`. `\p{...}`/`\P{...}` property escapes
  need `u` or `v`.
- With the `v` flag, classes nest and support difference (`[\p{L}--[a-z]]`)
  and intersection (`[[a-z]&&[aeiou]]`).
- Without `u` or `v`, the Annex B legacy forms work: octal escapes such as
  `\101`, `\8` and `\9` as digits, `\1` with too few groups as octal, a `{`
  or `}` or `]` that forms no syntax as a literal, `\c` without a letter as a
  backslash, `\x`/`\u` without hex digits and other identity escapes such as
  `\p` and `\k` as the letter itself. With `u` or `v` these are
  `SyntaxError`s.

Invalid literals fail during parsing with source locations. Invalid dynamic
patterns/flags throw catchable `SyntaxError` instances; incompatible method
receivers throw `TypeError` instances.

## Compatibility limits

This is a useful initial implementation, not full ECMAScript RegExp conformance.
The backend is `fancy-regex` 0.16 rather than a JavaScript regex VM.

- Matching operates on Rust Unicode scalar values in both `u` and non-`u`
  modes. UTF-16 result indices are reported, but matching individual surrogate
  halves, lone-surrogate escapes, and starting in the middle of a surrogate
  pair are unsupported: engine strings are Rust `String`s, which cannot hold
  a lone surrogate. The `u` flag does not implement the full Unicode
  escape/validation grammar. Case folding follows the backend's Unicode rules.
- The `v` flag's `\q{...}` class strings and properties of strings (such as
  `\p{RGI_Emoji}`) are `SyntaxError`s. Its stricter class-syntax validation
  is not enforced.
- Repeated-capture clearing (`/(?:(a)|b)+/` keeping a stale group) and
  variable-length lookbehind can differ from JavaScript or be rejected by the
  backend.
- Subclassing (`class X extends RegExp`) and `Symbol.species` are
  unsupported: classes cannot yet extend built-in constructors. `split`
  therefore always uses the native matcher and ignores a script-defined
  `exec`.
- Legacy statics are kept per thread (carried onto the engine's own threads
  and back) rather than per realm.
- A backreference inside its own group, as in `/(a\1)/`, is dropped because
  it always matches the empty string.
- Like `Symbol.iterator`, the regex well-known symbols are recognized as
  property keys by their `Symbol.*` description, so a script-made
  `Symbol('Symbol.match')` names the same key.
- Intrinsic regex properties are read-only own properties. Full ECMAScript
  accessor descriptors, enumerability, and generic prototype accessors are
  not modeled by the object system.
- Template substitutions use a lightweight lexical goal to find their closing
  brace before the parser re-parses their source. Regex operands and common
  statement bodies work; arbitrary class/declaration grammar inside a
  substitution is not a complete ECMAScript lexical-goal implementation.
- Patterns are limited to 64 KiB and delegated compiled patterns to 2 MiB.
  The backtracking backend stops after 100,000 backtracking steps with a
  structured `Limit` error. This budget is independent of the JS statement
  budget; linear matching and replacement callbacks use their existing host
  execution paths.

`crates/js/tests/regexp.rs` covers both engines, parsing/division boundaries,
state, replacement, splitting, UTF-16 offsets, bounded backtracking,
`matchAll`, `replaceAll`, `compile`, `v` sets, legacy escapes and statics,
`Symbol` dispatch, and overridden `exec`.
`crates/browser/tests/page_scripts.rs` verifies regex-driven DOM updates across
page scripts without accessing an external sign-in service.
