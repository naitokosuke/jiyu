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
      # The checkout every worktree of this repository belongs to, from
      # git's common directory, so that worktrees share one cargo home and
      # one Kani home instead of each downloading the registry and Kani
      # again (#306). Outside git, or with a common directory not named
      # `.git`, the shell's own directory, as before.
      checkoutRoot = ''
        jiyu_common="$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null)"
        case "$jiyu_common" in
          */.git) jiyu_root="''${jiyu_common%/.git}" ;;
          *) jiyu_root="$PWD" ;;
        esac
        unset jiyu_common
      '';
    in
    {
      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell ({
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
          shellHook = checkoutRoot + ''
            export CARGO_HOME="$jiyu_root/.cargo-home"
            export KANI_HOME="$jiyu_root/.kani-home"
            unset jiyu_root
          '';
        }
        # On macOS the shell's C compiler links Rust's libiconv from the nix
        # store by its absolute path, and nothing roots that path for a
        # binary copied out of target/: it stops starting at the next
        # garbage collection. Linking with the system compiler, against the
        # system SDK, gives /usr/lib/libiconv.2.dylib instead. The shell's
        # DEVELOPER_DIR and SDKROOT would send /usr/bin/cc back to the nix
        # toolchain and SDK, so they are dropped for the link alone.
        // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
          "CARGO_TARGET_${pkgs.stdenv.hostPlatform.rust.cargoEnvVarTarget}_LINKER" =
            pkgs.writeShellScript "system-cc" ''
              unset DEVELOPER_DIR SDKROOT
              exec /usr/bin/cc "$@"
            '';
        });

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
          shellHook = checkoutRoot + ''
            export CARGO_HOME="$jiyu_root/.cargo-home"
            unset jiyu_root
          '';
        };
      });
    };
}
