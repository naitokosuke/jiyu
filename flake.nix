{
  description = "jiyu development environment, with the Rust pinned in rust-toolchain.toml";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      systems = [
        "aarch64-darwin"
        "x86_64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f (
            import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
            }
          )
        );
    in
    {
      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml)
            pkgs.cargo-deny
            # Mutation testing: `cargo mutants -p jiyu-core` says which
            # rewrites of the code the tests fail to notice
            # (docs/design/README.md, 検証の方針).
            pkgs.cargo-mutants
            # CBMC, which Kani runs the proofs through, preprocesses its C
            # runtime with a tool it insists on calling `gcc`. The shell's C
            # compiler is clang, so this answers to that name with it.
            (pkgs.writeShellScriptBin "gcc" ''exec ${pkgs.stdenv.cc}/bin/cc "$@"'')
          ];
          # Cargo looks for subcommands in $CARGO_HOME/bin before PATH, so a
          # rustup install in ~/.cargo/bin would run its own clippy and rustfmt.
          # A cargo home of the shell's own keeps the pinned ones in use.
          #
          # Kani is not in nixpkgs. `cargo install --locked kani-verifier`
          # puts `cargo-kani` in that cargo home, and `cargo kani setup`
          # fetches Kani's own Rust and CBMC into $KANI_HOME, which this
          # keeps inside the checkout beside it. Then `cargo kani -p
          # jiyu-core` runs the proofs (docs/design/README.md, 検証の方針).
          shellHook = ''
            export CARGO_HOME="$PWD/.cargo-home"
            export KANI_HOME="$PWD/.kani-home"
          '';
        };

        # Miri interprets the tests and catches the undefined behaviour a
        # native run can let pass (docs/design/README.md, 検証の方針):
        # `nix develop .#miri -c cargo miri test -p jiyu-platform`.
        #
        # A shell of its own, because Miri ships with nightly alone and a
        # second Rust in the default shell would shadow the pinned one.
        miri = pkgs.mkShell {
          packages = [
            (pkgs.rust-bin.selectLatestNightlyWith (
              toolchain: toolchain.minimal.override { extensions = [ "miri" "rust-src" ]; }
            ))
          ];
          shellHook = ''
            export CARGO_HOME="$PWD/.cargo-home"
          '';
        };
      });
    };
}
