# A.2 Traits, Generics and `dyn`

Rust has two ways to write code that works with many types: **generics**, resolved at compile time, and **trait objects** (`dyn Trait`), resolved at run time. The book uses both, often for the same trait, and the boundary between them is where most of the design decisions in `tern`'s tool system come from. This page covers how each works, what `async fn` in traits changes, and the pattern the book uses to get the benefits of both.

## Generics: one copy per type

```rust
trait Sandbox {
    fn name(&self) -> &str;
}

fn describe<S: Sandbox>(sandbox: &S) -> String {
    format!("running in {}", sandbox.name())
}
```

The compiler generates a separate `describe` for every `S` it's called with (*monomorphization*). Calls are direct, so they can be inlined, and the trait can use anything, including `async fn`, associated types and generic methods. The costs: every call site must know the concrete type at compile time, and you can't put two different `S` types in one `Vec<S>`.

`impl Trait` in argument position is shorthand for the same thing: `fn describe(sandbox: &impl Sandbox)`. In return position, `-> impl Trait` means "one concrete type, which I'm not naming": the caller can use it only through the trait. Chapter 18's `EventLog::follow` returns `impl Stream<Item = Event>`, because the real type, built by `unfold` from a closure, can't be written down.

## Trait objects: one copy, a vtable

```rust
trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn read_only(&self) -> bool;
}

struct ReadFile;
struct EditFile;

impl Tool for ReadFile {
    fn name(&self) -> &'static str { "read_file" }
    fn read_only(&self) -> bool { true }
}

impl Tool for EditFile {
    fn name(&self) -> &'static str { "edit_file" }
    fn read_only(&self) -> bool { false }
}

fn registry() -> Vec<Box<dyn Tool>> {
    vec![Box::new(ReadFile), Box::new(EditFile)] // different types, one Vec
}
```

A `Box<dyn Tool>` is two pointers: one to the data, one to a *vtable*, a table of function pointers for that type's implementation. Calls go through the table. That's what lets a list hold different types, and what lets `tern` look up a tool by name at run time, when the model asks for it.

The `Send + Sync` supertraits matter: they make `dyn Tool` itself `Send + Sync`, so a `Vec<Box<dyn Tool>>` can be shared across tasks in an `Arc`. Without them, every use would have to say `Box<dyn Tool + Send + Sync>`.

## Dyn compatibility

Not every trait can become a trait object. A vtable needs a fixed set of function pointers, so the trait's methods can't be generic, can't return `Self` by value, and, the one that matters here, can't be `async fn`:

<!-- check: fail E0038 -->
```rust
trait Tool {
    async fn call(&self, input: &str) -> String;
}

struct Echo;

impl Tool for Echo {
    async fn call(&self, input: &str) -> String { input.to_string() }
}

fn main() {
    let tools: Vec<Box<dyn Tool>> = vec![Box::new(Echo)];
    let _ = tools.len();
}
```

```text
error[E0038]: the trait `Tool` is not dyn compatible
note: for a trait to be dyn compatible it needs to allow building a vtable
  = help: consider moving `call` to another trait
```

An `async fn` in a trait returns a different, unnamed future type for every implementation, with a different size, and a vtable entry can't return "some future of unknown size". The fix is to return a future of *known* size: a pointer to a heap-allocated one.

```rust
use futures::future::BoxFuture;

trait Tool: Send + Sync {
    fn call<'a>(&'a self, input: &'a str) -> BoxFuture<'a, String>;
}

struct Echo;

impl Tool for Echo {
    fn call<'a>(&'a self, input: &'a str) -> BoxFuture<'a, String> {
        Box::pin(async move { input.to_string() })
    }
}
```

That works, and it's unpleasant to write for every tool: explicit lifetimes, `Box::pin`, an `async move` block.

## Both: a friendly trait and an object-safe one

Chapter 10's answer is two traits. Tool authors implement a generic-friendly trait with an `async fn` and typed arguments; the registry stores an object-safe trait; a **blanket implementation** turns every implementation of the first into an implementation of the second:

```rust
use futures::future::BoxFuture;
use serde::de::DeserializeOwned;

trait TypedTool: Send + Sync + 'static {
    const NAME: &'static str;
    type Args: DeserializeOwned + Send;
    // Implementations write `async fn run`; the signature promises the future is Send.
    fn run(&self, args: Self::Args) -> impl Future<Output = Result<String, String>> + Send;
}

trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn call<'a>(&'a self, input: &'a serde_json::Value) -> BoxFuture<'a, Result<String, String>>;
}

impl<T: TypedTool> Tool for T {
    fn name(&self) -> &'static str {
        T::NAME
    }
    fn call<'a>(&'a self, input: &'a serde_json::Value) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let args: T::Args = serde_json::from_value(input.clone()).map_err(|e| format!("invalid arguments: {e}"))?;
            self.run(args).await
        })
    }
}

struct ReadFile;

#[derive(serde::Deserialize)]
struct ReadArgs {
    path: String,
}

impl TypedTool for ReadFile {
    const NAME: &'static str = "read_file";
    type Args = ReadArgs;
    async fn run(&self, args: ReadArgs) -> Result<String, String> {
        tokio::fs::read_to_string(&args.path).await.map_err(|e| e.to_string())
    }
}
```

The blanket impl does the boring parts once: parsing the JSON input into the tool's `Args` type (so a bad input becomes an error result for the model, chapter 9), boxing the future, and exposing the name. A new tool is a struct, an `Args` type and an `async fn`, like `ReadFile` above.

The one non-obvious line is the trait's `run`: it's declared as a function returning `impl Future<Output = …> + Send`, and implementations may still write it as `async fn`. Declaring it as `async fn run` in the trait would be shorter, but then the trait makes no promise that the future is `Send`, and the blanket impl can't box it into a `BoxFuture` (which requires `Send`): the compiler reports `E0277`, "cannot be sent between threads safely". The other way to state the requirement is *return type notation*, `impl<T> Tool for T where T: TypedTool<run(..): Send>`, which puts it on the blanket impl instead of the trait. On Rust 1.100 that's still unstable (`E0658: return type notation is experimental`), so the book uses the trait-side form, which also puts the requirement where implementors see it.

## Choosing

| Use generics when | Use `dyn` when |
|---|---|
| the type is known where the code is called | the set of types is open, or chosen at run time |
| the trait has `async fn`, associated types, or generic methods | you need a heterogeneous collection |
| the call is hot and inlining matters | compile time or binary size matters more |

In `tern`: the `Sandbox` trait (chapter 15) is used generically, because a run uses one sandbox type and the trait has an `async` method; `Tool` is used as `dyn`, because the registry holds many tool types and the model picks one by name; chapter 18's `Agent` is an `Arc<dyn Fn(...) -> BoxFuture<...>>`, so the server can be built with the real agent or a stand-in without becoming generic itself; and chapter 21's `TrialAgent` is generic again, because the eval harness is called with one agent at a time and tests benefit from a plain `async fn`.

## Function traits

Closures implement `Fn`, `FnMut` or `FnOnce`, depending on whether they read, mutate or consume what they capture. Functions that take callbacks (chapter 6's workflows, chapter 19's `escalate`, chapter 21's sandbox factory) are generic over them:

```rust
async fn retry<F, Fut, T, E>(mut attempt: F, times: u32) -> Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let mut last = attempt().await;
    for _ in 1..times {
        if last.is_ok() {
            break;
        }
        last = attempt().await;
    }
    last
}
```

The pair `F: FnMut() -> Fut, Fut: Future` is how you accept "an async closure" in a way that works on every Rust version the book supports. Rust's async closures (`async || { … }` and the `AsyncFn` traits) express the same thing directly and also let the returned future borrow from the closure; they're the better choice in new code where that borrowing matters.

## Extension traits and blanket impls

A trait defined in your crate can be implemented for types from other crates, which is how you add methods to them. Chapter 20 uses `tracing`'s `Instrument` trait, implemented for every `Future`, to write `future.instrument(span)`; `futures::StreamExt` adds `map`, `buffer_unordered` and the rest to every `Stream`. The same mechanism gives `tern` its `TypedTool` → `Tool` bridge. The rule that keeps it sane, *coherence*: you can implement a trait for a type only if you own the trait or the type, so two crates can't provide conflicting implementations.

## Takeaways

- Generics are compile-time and flexible; trait objects are run-time and allow mixed collections.
- A trait with `async fn` isn't dyn-compatible; return a `BoxFuture` from the object-safe version.
- Two traits plus a blanket impl give tool authors `async fn` and the registry `dyn`.
- State `Send` requirements on futures in the trait (`-> impl Future + Send`); return type notation, the alternative, is still unstable.
- Accept async callbacks as `F: Fn() -> Fut, Fut: Future`, or with async closures where the future must borrow from the closure.
