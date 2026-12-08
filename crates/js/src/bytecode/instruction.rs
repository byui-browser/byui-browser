//! Instructions understood by the bytecode virtual machine.

use crate::ast::{BinaryOperator, UnaryOperator, VarKind};

/// The iteration source used by a `for...of` or `for...in` loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IterationKind {
    /// Iterate values from arrays and strings.
    Of,
    /// Iterate enumerable own keys from objects and arrays.
    In,
}

/// A single stack-machine instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instruction {
    /// Pushes a constant from the chunk's constant pool.
    Constant(u16),
    /// Creates a fresh regular expression from pattern and flag string
    /// constants, addressed by their constant-pool indices.
    NewRegExp {
        /// Constant-pool index of the pattern string.
        pattern: u16,
        /// Constant-pool index of the flags string.
        flags: u16,
    },
    /// Discards the value at the top of the stack.
    Pop,
    /// Moves the value `n` places below the top to the top: with `n = 2`,
    /// `[a, b, c]` becomes `[b, c, a]`. The inverse of [`Self::MoveTop`].
    Lift(u16),
    /// Pushes the next value of the active iterator (see
    /// [`Self::IteratorStart`]), or `undefined` once it is exhausted. Array
    /// destructuring uses it for each element.
    IteratorStep,
    /// Pushes a new array holding every remaining value of the active
    /// iterator. Array destructuring uses it for a rest element.
    IteratorRest,
    /// Object destructuring rest: pops `count` keys, then the source, and
    /// pushes a new object with the source's own enumerable properties
    /// except those keys.
    ObjectRest(u16),
    /// Replaces the innermost scope with a fresh scope holding the same
    /// values, so closures created in one iteration of a `for (let ...)`
    /// loop keep that iteration's bindings.
    RenewScope,
    /// Pushes a new array of the call arguments from this zero-based
    /// position on; used for rest parameters.
    LoadArgumentsFrom(u16),
    /// Pushes `new.target`: the constructor of the running construction, or
    /// `undefined` in an ordinary call.
    LoadNewTarget,
    /// `super(...args)` with spread arguments: pops the argument array and
    /// runs the parent constructor like [`Self::SuperCall`].
    SuperCallSpread,
    /// Reads `super[key]`: pops the key and pushes the property from the
    /// home object's prototype.
    LoadSuperComputedProperty,
    /// Suspends the running async function until the popped value settles.
    /// When resumed, the fulfilled value is pushed, or the rejection reason
    /// is thrown at this point.
    Await,
    /// Suspends the running generator, producing the popped value from
    /// `next()`. When resumed, the value passed to `next` is pushed, or the
    /// value passed to `throw` is thrown at this point.
    Yield,
    /// Pops a value and pushes its iterator, from its `Symbol.iterator`
    /// method.
    GetIterator,
    /// One step of `yield*`: with `[iterator, received]` on the stack, calls
    /// `iterator.next(received)`. When the result is done, both are replaced
    /// by its value and execution jumps to the target; otherwise the
    /// iterator stays and the result's value is pushed for re-yielding.
    DelegateNext(usize),
    /// Swaps the two values at the top of the stack.
    Swap,
    /// Jumps unconditionally to an instruction offset.
    Jump(usize),
    /// Returns the top value, or `undefined` when the stack is empty.
    Return,
    /// Applies a unary operator to the top stack value.
    Unary(UnaryOperator),
    /// Applies a binary operator to the two top stack values.
    Binary(BinaryOperator),
    /// Jumps when the top value is falsy without consuming it.
    JumpIfFalse(usize),
    /// Jumps when the top value is truthy without consuming it.
    JumpIfTrue(usize),
    /// Reads a named property: pops the object and pushes the value stored
    /// under the string constant at this pool index.
    ///
    /// A missing property reads as `undefined`. Reading any property of a
    /// non-object is a runtime error, matching the tree-walk evaluator.
    LoadProperty(u16),
    /// Reads a computed property: pops the key, then the object, and pushes
    /// the value. The key is converted to a string, so `1` and `'1'` name the
    /// same property.
    LoadComputedProperty,
    /// Writes a named property: pops the value, then the object, stores the
    /// value under the string constant at this pool index, and pushes the
    /// value back as the expression's result.
    ///
    /// The target is checked only after the value has been evaluated, so a
    /// non-object target fails after the value's side effects.
    StoreProperty(u16),
    /// Writes a computed property: pops the value, the key, then the object,
    /// stores the value under the stringified key, and pushes the value back.
    StoreComputedProperty,
    /// Pushes a new empty object, the start of an object literal.
    NewObject,
    /// Creates an array from the next `count` stack values, preserving order.
    NewArray(u16),
    /// Adds an object literal property: pops the value, stores it on the
    /// object now at the top of the stack under the string constant at this
    /// pool index, and leaves the object on the stack.
    DefineProperty(u16),
    /// Adds a computed object literal property: pops the value, then the
    /// key, stores the value under the stringified key on the object now at
    /// the top of the stack, and leaves the object on the stack.
    DefineComputedProperty,
    /// Duplicates the value at the top of the stack.
    Dup,
    /// Duplicates the two values at the top of the stack, keeping their
    /// order: `[a, b]` becomes `[a, b, a, b]`. Used by compound assignment and
    /// update expressions, which read and write the same object and key.
    Dup2,
    /// Moves the top value beneath the `n` values below it: with `n = 2`,
    /// `[a, b, c]` becomes `[c, a, b]`. The operand is the count of values
    /// passed over and must not exceed the stack height minus one. Postfix
    /// updates use it to leave the old value under the object and key.
    MoveTop(u16),
    /// Jumps when the top value is `null` or `undefined` without consuming
    /// it. Optional chains and `??` use it.
    JumpIfNullish(usize),
    /// Removes a named property: pops the object and pushes the boolean
    /// result of `delete`. The operand is the property name's constant-pool
    /// index. Deleting from `null` or `undefined` is a runtime error.
    DeleteProperty(u16),
    /// Removes a computed property: pops the key, then the object, and pushes
    /// the boolean result of `delete`.
    DeleteComputedProperty,
    /// Appends a value to the array beneath it: pops the value and leaves the
    /// array on the stack. Used to build array literals that contain spread.
    ArrayPush,
    /// Appends every element of an iterable to the array beneath it: pops an
    /// array or string and leaves the array on the stack. Any other value is
    /// a runtime error.
    ArrayExtend,
    /// Starts an internal array/string or object-key iteration.
    IteratorStart(IterationKind),
    /// Pushes the next iteration value, or jumps when iteration is complete.
    IteratorNext(usize),
    /// Releases the active iterator during an abrupt loop exit.
    IteratorEnd,
    /// Copies the own enumerable properties of the popped value onto the
    /// object beneath it, which stays on the stack. Object literal spread.
    SpreadProperties,
    /// Calls a function with `this` set to `undefined`, taking the arguments
    /// from an array: pops the argument array, then the callee, and pushes
    /// the result. Used when a call has a spread argument.
    CallSpread,
    /// Calls a method with arguments from an array: pops the argument array,
    /// then the callee, then the receiver, and pushes the result.
    CallMethodSpread,
    /// Constructs an instance with arguments from an array: pops the argument
    /// array, then the constructor, and pushes the new object.
    NewSpread,
    /// Pushes the running function's `this` receiver.
    ///
    /// At the top level this is `undefined`. In a derived constructor it is
    /// an error until `super(...)` has returned.
    LoadThis,
    /// Pushes the call argument at this position, or `undefined` when the
    /// caller passed fewer arguments.
    LoadArgument(u16),
    /// Pushes the running function's arguments as an array-like value with
    /// indexed elements and a `length` property. Arrow functions inherit this
    /// binding lexically and therefore do not emit this instruction.
    LoadArguments,
    /// Reads a binding captured by the running function.
    LoadCapture {
        /// Capture index.
        index: u16,
        /// Binding-name pool index used in diagnostics.
        name: u16,
    },
    /// Stores the value on top of the stack into a captured binding.
    StoreCapture {
        /// Capture index.
        index: u16,
        /// Binding-name pool index used in diagnostics.
        name: u16,
    },
    /// Pushes a new function value made from the template at this index of
    /// [`Chunk::functions`](super::Chunk::functions).
    MakeFunction(u16),
    /// Calls a function with `this` set to `undefined`: pops the arguments,
    /// then the callee, and pushes the result. The operand is the argument
    /// count.
    ///
    /// Class constructors cannot be called this way.
    Call(u16),
    /// Calls a method: pops the arguments, then the callee, then the receiver
    /// that becomes `this`, and pushes the result.
    CallMethod(u16),
    /// Calls a named method and retains the property name for diagnostics.
    CallMethodNamed {
        /// Number of arguments.
        count: u16,
        /// Constant-pool index of the property name.
        name: u16,
    },
    /// Constructs an instance: pops the arguments, then the constructor, and
    /// pushes the new object, or the object the constructor returned.
    ///
    /// A constructor that returns a non-object value yields the new instance
    /// instead. The instance's prototype is the constructor's `prototype`
    /// property.
    New(u16),
    /// Runs the parent constructor from a derived constructor: pops the
    /// arguments, binds `this` to the constructed instance, and pushes it.
    ///
    /// Calling it twice in one constructor is an error.
    SuperCall(u16),
    /// Reads a method through `super`: pushes the property named by the
    /// string constant at this pool index, looked up starting from the parent
    /// of the running method's home prototype. A missing property reads as
    /// `undefined`.
    LoadSuperProperty(u16),
    /// Defines a class: pops the superclass when `has_superclass` is set, and
    /// pushes the class constructor made from the template at `function`.
    ///
    /// The class gets a `prototype` object whose own prototype is the
    /// superclass's `prototype`, so instances inherit the parent's methods.
    DefineClass {
        /// Index of the constructor template in the function pool.
        function: u16,
        /// Whether a superclass value is on the stack.
        has_superclass: bool,
    },
    /// Adds a method to the class on top of the stack, leaving the class
    /// there. The method becomes a property of the class's `prototype`.
    DefineMethod {
        /// Index of the method template in the function pool.
        function: u16,
        /// Constant-pool index of the method name string.
        name: u16,
    },
    /// Adds a method to the class constructor itself.
    DefineStaticMethod {
        /// Index of the method template in the function pool.
        function: u16,
        /// Constant-pool index of the method name.
        name: u16,
    },
    /// Adds a method whose key is the value on top of the class.
    DefineComputedMethod {
        /// Index of the method template in the function pool.
        function: u16,
        /// Whether the method is static.
        is_static: bool,
    },
    /// Adds or updates a script getter/setter on the class or prototype.
    DefineAccessor {
        /// Index of the method template in the function pool.
        function: u16,
        /// Property name constant, or `u16::MAX` for a computed key.
        name: u16,
        /// Getter or setter.
        is_setter: bool,
        /// Whether the accessor belongs to the constructor.
        is_static: bool,
    },
    /// Pops a getter or setter function and installs it as an accessor of
    /// the object literal left below it. For a computed key (`name` is
    /// `u16::MAX`) the key is popped from just below the function first.
    DefineObjectAccessor {
        /// Property name constant, or `u16::MAX` for a computed key.
        name: u16,
        /// Setter (`set key(v) {}`) rather than getter (`get key() {}`).
        is_setter: bool,
    },
    /// Defines a named static field on the class constructor.
    DefineStaticField(u16),
    /// Defines a static field using the key on top of the class.
    DefineComputedStaticField,
    /// Throws the value popped from the stack as an exception.
    ///
    /// The VM unwinds to the innermost active handler, which may belong to a
    /// calling frame, and jumps to its target with the thrown value on the
    /// stack. With no handler the script fails with a
    /// [`JsErrorCategory::Thrown`](crate::JsErrorCategory::Thrown) error.
    Throw,
    /// Registers an exception handler that stays active until the matching
    /// [`Instruction::ExitTry`].
    ///
    /// The operand is the instruction offset to run when a catchable error
    /// is raised while the handler is active, from this frame or any callee.
    /// The VM first restores the operand stack height and the lexical scope
    /// depth recorded here, discards the frames of callees, and pushes the
    /// thrown value, so the target starts with exactly one extra value. Both
    /// `throw` and runtime or host errors take this path; limit errors do not.
    EnterTry(usize),
    /// Removes the innermost exception handler, which must belong to the
    /// running frame. A handler that fires is removed automatically.
    ExitTry,
    /// Enters a lexical environment with `slot_count` slots.
    EnterScope(u16),
    /// Leaves the current lexical environment.
    ExitScope,
    /// Declares a global binding before the program body runs.
    DeclareGlobal {
        /// Slot index in the global environment.
        slot: u16,
        /// Binding mutability and declaration kind.
        kind: VarKind,
        /// Index into [`Chunk::names`](super::Chunk::names).
        name: u16,
    },
    /// Declares a binding in the current lexical environment.
    DeclareLocal {
        /// Slot index in the current lexical environment.
        slot: u16,
        /// Binding mutability and declaration kind.
        kind: VarKind,
        /// Index into [`Chunk::names`](super::Chunk::names).
        name: u16,
    },
    /// Reads a binding from the global environment.
    LoadGlobal {
        /// Slot index in the global environment.
        slot: u16,
        /// Index into [`Chunk::names`](super::Chunk::names).
        name: u16,
    },
    /// Reads a binding from an enclosing lexical environment.
    LoadLocal {
        /// Number of lexical environments between the current and target scope.
        depth: u16,
        /// Slot index in the target environment.
        slot: u16,
        /// Index into [`Chunk::names`](super::Chunk::names).
        name: u16,
    },
    /// Initializes a global binding, popping its value from the stack.
    InitializeGlobal {
        /// Slot index in the global environment.
        slot: u16,
        /// Index into [`Chunk::names`](super::Chunk::names).
        name: u16,
    },
    /// Initializes a local binding, popping its value from the stack.
    InitializeLocal {
        /// Number of lexical environments between the current and target scope.
        /// It is nonzero for a `var` declared in a block, which belongs to
        /// the enclosing function's scope.
        depth: u16,
        /// Slot index in the target environment.
        slot: u16,
        /// Index into [`Chunk::names`](super::Chunk::names).
        name: u16,
    },
    /// Assigns a global binding, leaving the assigned value on the stack.
    StoreGlobal {
        /// Slot index in the global environment.
        slot: u16,
        /// Index into [`Chunk::names`](super::Chunk::names).
        name: u16,
    },
    /// Assigns a local binding, leaving the assigned value on the stack.
    StoreLocal {
        /// Number of lexical environments between the current and target scope.
        depth: u16,
        /// Slot index in the target environment.
        slot: u16,
        /// Index into [`Chunk::names`](super::Chunk::names).
        name: u16,
    },
    /// Reports a read of a name that is not declared in the compiled program.
    LoadUnresolved {
        /// Index into the chunk binding-name pool.
        name: u16,
    },
    /// Reports an assignment to a name that is not declared in the compiled program.
    StoreUnresolved {
        /// Index into the chunk binding-name pool.
        name: u16,
    },
    /// `typeof` of a name that is not declared in this chunk.
    ///
    /// At runtime the VM looks up persistent globals and builtins. A missing
    /// name yields `"undefined"` instead of a ReferenceError; a declared but
    /// uninitialized lexical binding still raises a TDZ error.
    TypeofUnresolved {
        /// Index into the chunk binding-name pool.
        name: u16,
    },
}
