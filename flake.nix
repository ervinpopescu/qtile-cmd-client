{
  description = "qticc - fast Rust command client for Qtile";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/23bf3288d87fd6d46b0f2ef6e7050b770839f5d6";
  };

  outputs =
    { nixpkgs, ... }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);

      mkQticc =
        pkgs:
        let
          lib = pkgs.lib;
          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./src
            ];
          };

          qticc = pkgs.rustPlatform.buildRustPackage {
            pname = cargoToml.package.name;
            version = cargoToml.package.version;
            inherit src;

            cargoLock.lockFile = ./Cargo.lock;

            # Tests run in checks.tests with --all-features to match CI without running twice.
            doCheck = false;

            meta = {
              description = "Fast Rust command client for Qtile";
              homepage = "https://github.com/ervinpopescu/qtile-cmd-client";
              license = lib.licenses.gpl3Only;
              mainProgram = "qticc";
            };
          };

          mkCargoCheck =
            name: extraNativeBuildInputs: command:
            pkgs.stdenv.mkDerivation {
              name = "qticc-${name}";
              inherit src;
              cargoDeps = qticc.cargoDeps;

              nativeBuildInputs = [
                pkgs.cargo
                pkgs.rustc
                pkgs.rustPlatform.cargoSetupHook
              ]
              ++ extraNativeBuildInputs;

              buildPhase = ''
                runHook preBuild
                export HOME="$(mktemp -d)"
                ${command}
                runHook postBuild
              '';

              installPhase = ''
                runHook preInstall
                touch "$out"
                runHook postInstall
              '';
            };
        in
        {
          inherit src qticc mkCargoCheck;
        };
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          built = mkQticc pkgs;
        in
        {
          qticc = built.qticc;
          default = built.qticc;
        }
      );

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.cargo
            pkgs.rustc
            pkgs.clippy
            pkgs.rustfmt
            pkgs.cargo-llvm-cov
            pkgs.just
            pkgs.pre-commit
            pkgs.shellcheck
            pkgs.nixfmt
          ];
          env = {
            LLVM_COV = "${pkgs.rustc.llvmPackages.llvm}/bin/llvm-cov";
            LLVM_PROFDATA = "${pkgs.rustc.llvmPackages.llvm}/bin/llvm-profdata";
          };
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);

      checks = forAllSystems (
        pkgs:
        let
          built = mkQticc pkgs;
        in
        {
          build = built.qticc;
          # Ignored tests require a live Qtile socket (X11 or Wayland) and stay in rust.yml.
          tests = built.mkCargoCheck "tests" [ ] ''
            cargo test --all-features --offline --frozen
          '';
          clippy = built.mkCargoCheck "clippy" [ pkgs.clippy ] ''
            cargo clippy --all-features --all-targets --offline --frozen -- -D warnings
          '';
          fmt =
            pkgs.runCommand "qticc-fmt"
              {
                nativeBuildInputs = [
                  pkgs.cargo
                  pkgs.rustfmt
                  pkgs.nixfmt
                ];
              }
              ''
                cargo fmt --manifest-path ${built.src}/Cargo.toml -- --check
                nixfmt --check ${./flake.nix}
                touch "$out"
              '';
        }
      );
    };
}
