# JavaScript expression forms

This page lists the expression syntax the engine supports beyond plain
arithmetic, comparison, calls, and member access, how each form evaluates, and
what is rejected. Every form below parses, compiles to bytecode, and runs in
`Vm` with no evaluator fallback, and the tree-walk interpreter implements the
same semantics. `crates/js/tests/expressions.rs` runs each form through both
engines and requires the same value, error, and side effects.

## Supported forms

Regular-expression literals and the `RegExp` API are supported in both engines;
see [regular-expressions.md](regular-expressions.md) for behavior and limits.

| Form | Notes |
|---|---|
| `function (x) { return x; }`, `function recur(x) { ... }` | Function expressions create fresh closures, capture live enclosing bindings, accept callbacks and immediate invocation, and support `new`. A named expression has a private immutable recursive binding that parameters and locals may shadow. Parameters may have defaults, rest, and destructuring patterns, and functions may be `async` or generators (bytecode only; see below). See `crates/js/tests/function_expressions.rs`. |
| `test ? a : b` | Right associative. Only the chosen branch runs. |
| `a, b, c` | Evaluates every operand and yields the last. Commas in call arguments, array literals, object literals, and declarations still separate items. |
| `++x`, `x++`, `--x`, `x--` | Target is a variable or member. The old value is converted with `ToNumber`; a postfix update yields that number. `++` must be on the same line as its operand. |
| `x += y` and 11 more | `+= -= *= /= %= **= <<= >>= >>>= &= \|= ^=`. A member target's object and key are evaluated once, before the right side. |
| `x &&= y`, `x \|\|= y`, `x ??= y` | Skip the right side **and the store** when the left value decides the result, so `const c = 1; c \|\|= 2` is not an error. |
| `a ?? b` | Right side runs only for `null` or `undefined`. Mixing `??` with `\|\|` or `&&` without parentheses is a syntax error, as in JavaScript. |
| `typeof x`, `void x`, `+x` | `typeof` of an undeclared name is `"undefined"` instead of an error; other failures, such as reading an uninitialized `let`, still throw. Arrays and `null` are `"object"`. |
| `delete o.k`, `delete o[k]` | Returns a boolean. Removes own properties, leaving a hole in arrays. `length`, read-only, and host accessor properties are not deleted (`false`). Deleting from `null`/`undefined` or from a function is a runtime error. `delete name` and `delete a?.b` are syntax errors. |
| `k in o`, `v instanceof C` | `in` follows prototype chains for objects and arrays and needs an object, array, or function on the right. `instanceof` needs a function that has an object `prototype`, which only bytecode constructors (functions and classes) have. A non-object left side is `false`. |
| `a ** b` | Right associative; `-a ** b` is a syntax error. `1 ** Infinity` and a `NaN` exponent give `NaN`, as in JavaScript. |
| `` `a${b}c` `` | Substitutions are full comma expressions and can nest templates. Text is joined as `"" + value` would join it. Line breaks are kept (`\r\n` becomes `\n`). |
| `[...a]`, `f(...a)`, `new C(...a)`, `{ ...o }` | Array spread accepts arrays and strings; holes read as `undefined`. Object spread copies own enumerable properties of objects, arrays (indices, not `length`), and strings, and ignores `null`, `undefined`, and other primitives. |
| `a?.b`, `a?.[k]`, `a?.(x)` | A `null` or `undefined` base ends the **whole chain** (`a?.b.c.d`) with `undefined` and skips the remaining operands. A parenthesized chain ends the short circuit. |

Evaluation order is left to right everywhere, including the object-then-key
order of member targets. Reference errors for undeclared names, assignment to
a constant, and use before initialization come from the same instruction in
both engines.

## Modern syntax (bytecode only)

These ES2015-ES2022 forms parse, compile to bytecode, and run in `Vm`. The
tree-walk interpreter rejects them with a runtime error, so `Automatic` mode
never falls back for them. `crates/js/tests/modern_syntax.rs` covers each.

| Form | Notes |
|---|---|
| `function f(a, b = a, ...rest)`, `({x}) => x` | The parser lowers defaults, rest, and destructuring parameters to hidden parameter names plus statements at the start of the body, evaluated left to right. Defaults share the body's scope, and `length` counts every parameter before a rest parameter. |
| `let [a, , b = 1, ...r] = v`, `const {x, y: {z} = {}, ...o} = v` | Holes, nesting, defaults, rest elements and properties, and computed keys. Array patterns use the iterator protocol but do not close an iterator they stop reading early. A rest property after a computed key is unsupported. |
| `[a, b] = [b, a]`, `({k: o.v} = src)` | Assignment patterns accept names and member expressions. |
| `for (const [k, v] of o)`, `catch ({message})` | Destructuring `for` heads and `catch` parameters. `let`/`const` loop bindings are fresh for every iteration, also in `for (let i = 0; ...)` loops that create closures. |
| `` tag`a${b}` `` | The tag gets the cooked strings array, whose `raw` property holds the raw texts, then the substitutions. A member tag is called as a method. The strings array is not frozen or cached per call site. |
| `function* g() { yield x; yield* it; }` | Generator objects support `next`, `throw`, `return`, and `Symbol.iterator`. `return()` skips pending `finally` blocks, and `yield*` forwards only `next` to the inner iterator. |
| `async function f() { await p; }`, `async () => {}` | Async functions and methods return promises and resume from promise jobs. Async generators and `for await` are unsupported. |
| `class A extends B { #x = 1; static { } static s = this; }` | Private names are stored under internal `[[#x]]` keys, which enumeration, `Object.keys`, and `JSON.stringify` skip; they are not truly private or class-unique. Classes may extend host constructors such as `Error`. Instance fields run at the start of a base constructor and after each `super(...)` in a derived one; computed field keys are evaluated at every construction. |
| `new.target`, `super[k]`, `#x in o` | `new.target` is `undefined` in arrows. Arrows inside methods read `super` through the method. |
| `1_000`, `0b101`, `0o17`, `10n` | A BigInt literal becomes the equivalent number: the engine has no BigInt type, so `typeof 10n` is `"number"` and large values lose precision. |
| `'\101'`, `'\ud800'` | Legacy octal escapes work in string literals (not templates). A lone surrogate escape decodes to U+FFFD, also in regular expressions, because Rust strings cannot hold unpaired surrogates. |

## Rejected syntax

Each of these is rejected deterministically while parsing (a `Syntax` error
with a line and column) and never reaches the evaluator:

- Tagged templates in an optional chain (``a?.b`x` ``).
- `delete name` (bare identifier) and `delete` of an optional chain.
- `-a ** b` and the other unary operators directly before `**`.
- Mixing `??` with `||`/`&&` without parentheses.
- Assigning to, updating, or `new`-ing an optional chain (`a?.b = 1`,
  `a?.b++`, `new a?.b()`).
- Update or compound assignment on anything but a variable or member
  (`1++`, `(a + b) += 1`).
- A rest parameter that is not last (`function f(...a, b)`), and spread
  anywhere but an array literal, call/`new` arguments, or an object literal.
- Modules (`import`/`export`), `with`, and other syntax not listed here.

## Known limitations

These parse and run, but differ from full JavaScript. Each is documented next
to its implementation:

- **Legacy function declarations in the tree-walk interpreter** still require
  an explicit receiver entry point to enable `this`. Function expressions bind
  their call receiver in both engines; plain calls receive `undefined`.
- **`in` and array holes**: an elision such as `[1, , 3]` stores `undefined`,
  so `1 in [1, , 3]` is `true`. A hole made by `delete a[1]` is truly absent.
- **`instanceof` on the interpreter**: script functions have no `prototype`,
  so it throws "Function has a non-object prototype". The VM supports classes
  and constructor functions.
- **Template literals and `+`**: substitutions use the engine's `+`
  conversion (`valueOf` before `toString` for objects), not `ToString`.
- **Iterator protocol**: spread, `for...of`, and array destructuring read
  arrays and strings directly and other objects through `Symbol.iterator`.
- **`delete` on functions** is a runtime error instead of a property removal.
- **Large array literals**: a literal with 65,536 or more elements without
  spread is not compiled; build it with spread or a loop.
- **Class members**: the VM supports static/instance methods and fields,
  computed names, accessors, static blocks, private names (see above), and
  class expressions. Methods capture enclosing bindings like any closure.
