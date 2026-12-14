# TODO

- Which design patterns ryo use and which can be applied to simplify the code?
- https://github.com/ryancbuckley/clif-to-wasm and https://github.com/bytecodealliance/waffle from https://github.com/bytecodealliance/wasmtime/issues/2566#issuecomment-6563915721
- cache Valgrind Docker image for CI; it takes 9 minutes 29 seconds just to install it
- https://github.com/rust-lang/compiler-builtins/blob/main/libm/README.md
- FFI: https://verdagon.dev/blog/fearless-ffi
- add support for https://build-server-protocol.github.io/
- https://1brc.dev/ as exercise for the language
- compare ryo with bend https://github.com/bendlang/bend/blob/main/guide/GUIDE.md
- slog
- ir --emit, add support, should we support asm too?
- fix: build, add -o argument
- documentation on functions and for the IDE
- gaming ffi, write a pong
- benchmarks <https://github.com/kostya/benchmarks>
- github support https://github.com/github-linguist/linguist/blob/main/CONTRIBUTING.md#language-extension-and-filename-usage-requirements
- [cargo crap rules](https://minikin.me/blog/cargo-crap):

  ```sh
  cargo llvm-cov --workspace --lcov --output-path lcov.info  # 1. generate LCOV
  cargo crap --workspace --lcov lcov.info                     # 2. analyze
  ```

- [ ] <https://github.com/tigerbeetle/tigerbeetle/blob/main/docs/TIGER_STYLE.md>
- [ ] FFI tests: sqlite(included), raylib(external)
- [ ] [Debug Adapter Protocol](https://microsoft.github.io/debug-adapter-protocol/)
- [ ] [Go by Example](https://www.mintlify.com/mmcgrana/gobyexample/introduction)
- [ ] Iterators
- [ ] Define Testing
- [ ] Printf Case study <https://ziglang.org/documentation/0.1.1/#case-study-printf>
- [ ] Debug Breakpoints <https://ziglang.org/documentation/0.1.1/#builtin-breakpoint>
- [ ] Zen of ryo. <https://dave.cheney.net/2020/02/23/the-zen-of-go>
- [ ] Add <https://scorecard.dev/>
- [ ] review for more <https://github.com/astral-sh/ruff/tree/main/.github/workflows>
- [ ] Effective Go. review and get insigths <https://go.dev/doc/effective_go>
- [ ] Integration with Notebooks [Jupytext](https://jupytext.readthedocs.io/en/latest/formats-scripts.html)
- [ ] Include integration for [Tilelang IR](https://github.com/tile-ai/tilelang)

## Resources

**Language Design**:

- [Language Design](https://cs.lmu.edu/~ray/notes/languagedesignnotes/)
- [Grammar visualizer](https://ohmjs.org/editor/)
- [Mojo Manual - Ownership](https://docs.modular.com/mojo/manual/values/ownership)
- [Mojo Ownership Notebook](https://github.com/modularml/mojo/blob/main/docs/manual/values/ownership.ipynb)
- [Mojo mental model](https://www.modular.com/blog/what-ownership-is-really-about-a-mental-model-approach)
- [Mojo Ownership deep dive](https://www.modular.com/blog/deep-dive-into-ownership-in-mojo)
- [Type Inference Course](https://course.ccs.neu.edu/cs4410sp19/lec_type-inference_notes.html)
- [Rustc Dev Guide - Type Inference](https://rustc-dev-guide.rust-lang.org/type-inference.html)
- [Pony Tutorial - Actors](https://tutorial.ponylang.io/types/actors) - Concurrency via actors
- [Hylo Programming Language](https://www.hylo-lang.org)

**Implementation Guides**:

- [Create Your Own Language with Rust](https://github.com/ehsanmok/create-your-own-lang-with-rust/tree/master)
- [createlang.rs](https://createlang.rs)
- [Rust by Example](https://doc.rust-lang.org/rust-by-example)
- [Pest Parser Book](https://pest.rs/book/)

**Compiler Infrastructure**:

- [MLIR Documentation](https://mlir.llvm.org/docs/Dialects/)
- [MLIR with Rust](https://edgl.dev/blog/mlir-with-rust/)
- [Melior - MLIR bindings for Rust](https://github.com/mlir-rs/melior)
- [Compiler Explorer](https://github.com/compiler-explorer/compiler-explorer)

**Concurrency Runtimes**:

- [Smol - Small async runtime](https://github.com/smol-rs/smol)
- [May - rust stackful coroutine library](https://github.com/Xudong-Huang/may)
- [corosensei - stackful coroutines](https://github.com/Amanieu/corosensei)
- [Pollster - Minimal executor](https://github.com/zesterer/pollster)
- [Zig's I/O discussion](https://kristoff.it/blog/zig-new-async-io/) - Function colorblindness
- [Go concurrency patterns](https://go.dev/tour/concurrency/) - Goroutines and channels

**Similar Projects**:

- [Tao Language](https://github.com/zesterer/tao)
- [Buzz Language](https://buzz-lang.dev/guide/)
- [edlang](https://github.com/edg-l/edlang)

**Learning Resources**:

- [Rustlings - Rust exercises](https://github.com/rust-lang/rustlings/)

**Libraries & Tools**:

- [Rhai - Embedded scripting for Rust](https://github.com/rhaiscript/rhai)
- [Wild - Fast linker](https://github.com/davidlattimore/wild)
- [HTTPX - Python HTTP client](https://www.python-httpx.org/) - Reference for HTTP library design
- [CRISP Code Principles](https://bitfieldconsulting.com/posts/crisp-code) - Correct, Readable, Idiomatic, Simple, Performant

**Color palette**:

- [Color Hunt](https://colorhunt.co/palette/ffd400ffc300ff8c00ff5f00)
