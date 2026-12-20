{
  description = "RSHELL: lightweight Rust desktop shell pieces for Hyprland";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # GPUI Fast 0.1.22 needs Rust 1.100 (stabilized `DropGuard`); nixpkgs ships 1.99.
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      };
      toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

      # Libraries GPUI loads at run time (dlopen): the Vulkan loader for wgpu,
      # the Wayland client and xkbcommon for input, fontconfig for fonts.
      runtimeLibs = with pkgs; [
        vulkan-loader
        wayland
        libxkbcommon
        fontconfig
        freetype
        libGL
      ];
      rustPlatform = pkgs.makeRustPlatform {
        cargo = toolchain;
        rustc = toolchain;
      };
      # In the native package, a path retained by a Rust panic location
      # brought the complete developer toolchain into the install closure.
      # Keep the same pinned compiler/std, but do not include dev extensions.
      rustVersion = (builtins.fromTOML (builtins.readFile ./rust-toolchain.toml)).toolchain.channel;
      nativeToolchain = pkgs.rust-bin.stable.${rustVersion}.minimal;
      nativeRustPlatform = pkgs.makeRustPlatform {
        cargo = nativeToolchain;
        rustc = nativeToolchain;
      };

      # Both packages need the workspace definitions; docs stay outside their store inputs.
      sourceFiles = pkgs.lib.fileset.unions [
        ./Cargo.toml
        ./Cargo.lock
        ./rust-toolchain.toml
        ./crates
      ];
      src = pkgs.lib.fileset.toSource {
        root = ./.;
        fileset = sourceFiles;
      };
      # The standalone native binary includes shared code/assets from start-menu,
      # but never builds either set of examples or the patched GPUI renderer.
      nativeSrc = pkgs.lib.fileset.toSource {
        root = ./.;
        fileset = pkgs.lib.fileset.difference sourceFiles (pkgs.lib.fileset.unions [
          ./crates/start-menu/examples
          ./crates/rshell-tray-core/examples
          ./crates/third-party/gpui-fast-wgpu
        ]);
      };

      gpui = rustPlatform.buildRustPackage {
        pname = "start-menu";
        version = "0.1.0";
        inherit src;
        cargoLock.lockFile = ./Cargo.lock;
        cargoBuildFlags = [ "-p" "start-menu" ];
        doCheck = false;
        nativeBuildInputs = [
          pkgs.pkg-config
          pkgs.makeWrapper
        ];
        buildInputs = runtimeLibs ++ [ pkgs.libxcb ];
        # GPUI dlopens these, so they must be on the library path at run time.
        postFixup = ''
          wrapProgram $out/bin/start-menu \
            --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath runtimeLibs}
        '';
        meta.mainProgram = "start-menu";
      };
      # Separate Cargo lock: the native build never vendors GPUI.
      native-test = nativeRustPlatform.buildRustPackage {
        pname = "rshell-native-test";
        version = "0.1.0";
        src = nativeSrc;
        cargoRoot = "crates/rshell-native-shm-spike";
        buildAndTestSubdir = "crates/rshell-native-shm-spike";
        cargoLock.lockFile = ./crates/rshell-native-shm-spike/Cargo.lock;
        cargoBuildFlags = [ "--bin" "rshell-native-shm-spike" ];
        cargoTestFlags = [ "--bin" "rshell-native-shm-spike" ];
        # Matched Nix builds use fat LTO to reduce the live native ELF footprint.
        env.CARGO_PROFILE_RELEASE_LTO = "fat";
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.wayland pkgs.libxkbcommon ];
        meta.mainProgram = "rshell-native-shm-spike";
      };
    in
    {
      packages.${system} = {
        default = native-test.overrideAttrs (old: {
          pname = "start-menu";
          desktopItem = ./packaging/share/rshell-start-menu.desktop;
          postInstall = (old.postInstall or "") + ''
            ln -s rshell-native-shm-spike "$out/bin/start-menu"
            desktopPath="$out/share/applications/rshell-start-menu.desktop"
            install -Dm644 "$desktopItem" "$desktopPath"
            substituteInPlace "$desktopPath" \
              --replace-fail 'Exec=start-menu show' "Exec=$out/bin/start-menu show" \
              --replace-fail 'TryExec=start-menu' "TryExec=$out/bin/start-menu"
          '';
          meta = old.meta // { mainProgram = "start-menu"; };
        });
        inherit native-test gpui;
      };

      devShells.${system} =
        let
          devInputs = {
            nativeBuildInputs = [
              toolchain
              pkgs.pkg-config
              pkgs.clang
              pkgs.mold
            ];
            buildInputs =
              runtimeLibs
              ++ (with pkgs; [
                openssl
                zstd
                libxcb
              ]);
            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
            RUST_BACKTRACE = "1";
          };
        in
        {
          default = pkgs.mkShell devInputs;

          # A developer-only shell. The production package gets no compositor,
          # input helpers or test-only libs.
          ui = pkgs.mkShell (devInputs // {
            nativeBuildInputs = devInputs.nativeBuildInputs ++ (with pkgs; [
              python3
              sway
              grim
              dbus
            ]);
            RSHELL_LAB_MESA_DIR = "${pkgs.mesa}";
            RSHELL_LAB_FONTCONFIG_FILE = pkgs.makeFontsConf {
              fontDirectories = [ pkgs.dejavu_fonts ];
            };
          });
        };
    };
}
