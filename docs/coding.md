# Coding guidelines

These rules apply to `src/`. `nix flake check` enforces lints and tests. Run `cargo fmt` yourself. This document covers what a reviewer still has to look for. A violation is a review finding.

`segno-vmd` runs as root and takes requests from a normal user. If two rules conflict, choose the one that makes a mistake harder to write.

## Layout

Put an empty line between logical units of work, for example between reading, deciding, acting and returning. Keep lines together when they do one thing, such as a value and the check that uses it. `rustfmt` does not add these lines.

```rust
let mut running = self.lock();

if running.contains_key(vm) {
    return Err(ReserveError::AlreadyRunning);
}

let slot = lowest_free_slot(&running, self.limit).ok_or(ReserveError::LimitReached)?;
running.insert(vm.clone(), slot);

Ok(Reservation::new(self, vm, slot))
```

**Keep the operation visible.** Do not hide a system call inside the arguments of a helper that adds context to its error. Call it first, then add the context.

```rust
at(&target, mount_bind(&source, &target).map_err(io::Error::from))?; // no

mount_bind(&source, &target).map_err(|error| MountError::new(&target, error))?; // yes
```

**Give each step a name.** If a function does several steps, move each step into a function that says what it does. The outer function then reads as the list of steps.

## Comments

If a comment explains what a function does or what its result means, change the name or the type. Comment only on an edge case, an external constraint or a business decision.

```rust
/// Waits for the next line and stops the VM when it exits. `None`: an I/O error. // no

// The mode first: after the change of the owner it needs CAP_FOWNER.             // yes
```

## Types

**Parse, do not validate.** A check returns a new type that proves the check. It never returns `()` or `bool` and leaves the caller with the old type.

```rust
fn check_path(path: &mut PathBuf, shared: bool) -> Result<(), String>; // no

impl RootOwnedFile {
    pub fn open(path: &Path) -> Result<Self, UntrustedFile>; // yes
}
```

- Parse at the edge: the configuration file, the request socket, `/proc` and the answers of Firecracker. Code behind the edge does not repeat the check.
- Keep the fields of a parsed type private. Its constructor is the only way to get one.
- Give the raw input its own private type, such as `RawConfig`. The rest of the program sees only `Config`.
- Use a type from `std` if it fits, such as `NonZeroU16`.

**Know what a type proves.** `RootOwnedFile` proves that the file was safe when we checked it. It does not prove that the file is still safe. Say so where the difference matters.

**Give each kind of ID and path its own type.** The user ID of a VM and the user ID of the configured user are both numbers, but one must never replace the other.

**Make wrong states impossible to write.**

- Use an enum for alternatives. Several `bool` or `Option` fields that depend on each other are an enum.
- Do not use a `bool` as an argument. Use an enum with named variants, or two functions.
- If steps have an order, give each stage its own type. A step takes the stage before it by value and returns the next one. A VM then cannot start before its jail is mounted.
- If an operation may run only once, take `self`.

**Match every variant by name.** Do not use `_` on our own enums, so a new variant does not compile until each `match` handles it.

## Errors

- Return expected failures as an enum for that operation. Do not use `String` as an error type.
- An error type lists only failures that the operation can return.
- Keep the data that identifies the failure, such as the path and the `io::Error`. Make the text only where it leaves the program: in the log or in a response.
- Do not drop an error with `.ok()` or `let _ =`. If a failure is harmless, write a comment that says why.
- Use `expect` only for a broken invariant. The text says why it cannot happen.

## Decisions and actions

**Keep decisions apart from system calls.** A pure function takes facts and returns a decision. A thin function reads the facts before it, or acts on the result after it.

```rust
let facts = FileFacts::read(path)?;
let trust = judge(facts);
```

Tests and proofs can then cover each decision without root and without a VM.

**Pass in what a function needs.** This includes directories, limits and the time limit of a start. `main` reads the configuration and connects the parts. Constants that name paths of the host belong there too.

**Dependencies between modules go one way.** The start of a VM does not import from the server that calls it.

**Give requests to Firecracker a type.** One module knows the HTTP methods, paths and JSON fields. Other modules do not build JSON.

## Cleanup

- A value that owns a mount, a process, a cgroup or a slot releases it on `Drop`, also after an error or a panic.
- One guard owns the teardown of a VM and its order. Rust does not allow moving a field out of a type with `Drop`, so the stage types hold the guard and have no `Drop` of their own.
- If a teardown fails, keep the slot reserved. Another VM must never get a user ID that may still be in use.
- `Drop` does not run when the service is killed. The next start of the service removes what is left.

## Dependencies

Each crate runs as root. Add one only if `std`, `rustix` and `serde` cannot do the work in a few clear lines. `unsafe` is forbidden.

## Tests and proofs

Use the cheapest tool that can find the mistake:

| Tool | Use it for |
|---|---|
| Types | States and orders of steps that must not exist |
| Kani proof | A rule that must hold for every input of a pure function |
| Unit test | Examples, parsers, files in a temporary directory |
| NixOS VM test | Mounts, users, cgroups, signals and the real Firecracker |

### Kani

[Kani](https://github.com/model-checking/kani) checks a function against all possible inputs. Write a proof for each pure function that decides about security, for example:

- No accepted owner and mode let a user other than root change the file.
- Two different slots never have the same user ID, and no slot has the user ID of root.

Put proofs next to the code, in a module that only Kani compiles:

```rust
#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn different_slots_have_different_user_ids() {
        let first: Slot = kani::any();
        let second: Slot = kani::any();
        kani::assume(first != second);

        assert_ne!(first.user_id(), second.user_id());
    }
}
```

- State the rule in the proof. Do not repeat the code of the function.
- Each `kani::assume` removes inputs from the proof. Use it only for inputs that the types or the caller rule out.
- Keep strings and loops out of proofs where possible, because they make a proof slow. Use unit tests for parsers.
- Kani does not see the kernel. A proof about a file mode says nothing about a mount, so the VM test must cover that.

### VM test

- Test through the request socket, as the worker does.
- Include hostile cases: another user, a guest that tries to leave its jail, a symlink in the vsock directory, and a kill at each stage of the start.
- When you fix a bug that only the VM test can find, add the case there.
