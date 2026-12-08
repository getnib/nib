{
  description = "nib: a minimal single-file Rust AI agent kernel";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f (import nixpkgs { inherit system; }));
    in {
      packages = forAllSystems (pkgs: {
        default = pkgs.rustPlatform.buildRustPackage {
          pname = "nibsh";
          version = "0.2.2";
          src = self;
          cargoLock.lockFile = ./Cargo.lock;
          meta = {
            description = "A minimal agent loop: one bash tool, editable transcript, cost meter";
            homepage = "https://getnib.github.io/nib/";
            license = pkgs.lib.licenses.mit;
            mainProgram = "nib";
          };
        };
      });
    };
}
