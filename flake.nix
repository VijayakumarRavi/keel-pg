{
  description = "Production-ready PostgreSQL operator with automated pgBackRest lifecycle management";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      supportedSystems = [ "x86_64-linux" "aarch64-linux" "aarch64-darwin" ];
      forAllSystems = f: nixpkgs.lib.genAttrs supportedSystems (system: f {
        inherit system;
        pkgs = import nixpkgs {
          inherit system;
        };
      });
    in {
      packages = forAllSystems ({ system, pkgs }: {
        autopgbackrest = pkgs.rustPlatform.buildRustPackage {
          pname = "autopgbackrest";
          version = "0.1.0";
          src = pkgs.lib.cleanSource ./.;

          cargoLock = {
            lockFile = ./Cargo.lock;
          };

          nativeBuildInputs = with pkgs; [
            pkg-config
          ];

          buildInputs = with pkgs; [
            openssl
          ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
            pkgs.apple-sdk
          ];

          # Skip unit tests that rely on linux-specific sysfs/cgroups during pure Nix build
          doCheck = false;

          meta = with pkgs.lib; {
            description = "Rust PID-1 operator for autopgbackrest — automated pgBackRest lifecycle management";
            homepage = "https://github.com/vjpr/autopgbackrest";
            license = licenses.mit;
            mainProgram = "autopgbackrest";
          };
        };
        default = self.packages.${system}.autopgbackrest;
      });

      apps = forAllSystems ({ system, pkgs }: {
        autopgbackrest = {
          type = "app";
          program = "${self.packages.${system}.autopgbackrest}/bin/autopgbackrest";
          meta = {
            description = "Production-ready PostgreSQL operator with automated pgBackRest lifecycle management";
          };
        };
        default = self.apps.${system}.autopgbackrest;
      });

      devShells = forAllSystems ({ system, pkgs }: {
        default = pkgs.mkShell {
          nativeBuildInputs = with pkgs; [
            # Rust toolchain
            cargo
            rustc
            rustfmt
            clippy
            rust-analyzer

            # Build tools
            pkg-config
            openssl

            # Runtime & test dependencies
            postgresql
            pgbackrest
            curl
          ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
            pkgs.apple-sdk
          ];

          shellHook = ''
            export RUST_BACKTRACE=1
            export PGPORT=''${PGPORT:-5432}
            export PGBACKREST_STANZA=''${PGBACKREST_STANZA:-production}
            if [ -t 1 ] && [ -t 0 ]; then
              echo "🚀 autopgbackrest dev shell loaded"
              echo "  rustc: $(rustc --version 2>/dev/null || echo 'not installed')"
              echo "  cargo: $(cargo --version 2>/dev/null || echo 'not installed')"
              echo "  psql: $(psql --version 2>/dev/null || echo 'not installed')"
              echo "  pgbackrest: $(pgbackrest version 2>/dev/null || echo 'not installed')"
            fi
          '';
        };
      });
    };
}
