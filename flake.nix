{
  description = "Olo desktop environment development shell";

  inputs = {
    nixpkgs.url = "nixpkgs";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay.url = "github:oxalica/rust-overlay";
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      rust-overlay
    }:
    flake-utils.lib.eachSystem [
      "aarch64-linux"
      "x86_64-linux"
    ] (
      system:
      let
        overlays = [ (import rust-overlay) ];
        pkgs = import nixpkgs {
          inherit system overlays;
        };
        rustToolchain = pkgs.pkgsBuildHost.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
      in
    {
      devShells = 
        let
          libdisplay-info-0_3 = pkgs.libdisplay-info.overrideAttrs (old: {
            version = "0.3.0";
            src = pkgs.fetchFromGitLab {
              domain = "gitlab.freedesktop.org";
              owner = "emersion";
              repo = "libdisplay-info";
              rev = "0.3.0";
              hash = "sha256-nXf2KGovNKvcchlHlzKBkAOeySMJXgxMpbi5z9gLrdc=";
            };
          });
        in
        {
        default = pkgs.mkShell {
          nativeBuildInputs = with pkgs; [
            pkg-config
            clang
            zig
            rustToolchain
            llvmPackages.libclang
            nasm
            mold
            cmake
            gnumake
            perl
            m4
            patchelf
            git-lfs
            python3
            python3Packages.pillow
          ];

          buildInputs = with pkgs; [
            wayland
            libxkbcommon
            libinput
            systemd
            libdrm
            libgbm
            libglvnd
            mesa
            seatd
            pixman
            libdisplay-info-0_3
            freetype
            harfbuzz
            fontconfig
            zlib
            xz
            bzip2
            pipewire
            elfutils
            linux-pam
            openssl
            sqlite
            dbus
            libpulseaudio
            vulkan-loader
          ];

          LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";

          shellHook = ''
            export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath (with pkgs; [
              wayland
              libxkbcommon
              libinput
              systemd
              libdrm
              libgbm
              libglvnd
              mesa
              seatd
              pixman
              libdisplay-info-0_3
              freetype
              harfbuzz
              fontconfig
              pipewire
              linux-pam
              openssl
              sqlite
              dbus
              libpulseaudio
              vulkan-loader
            ])}:''${LD_LIBRARY_PATH:-}"
            if command -v rustc >/dev/null 2>&1 && ! rustc --version | grep -q nightly; then
              export RUSTFLAGS="''${RUSTFLAGS:-}"
            fi
          '';
        };
      };
    });
}
