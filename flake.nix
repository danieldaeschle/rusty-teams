{
  description = "Rusty Teams, a native Microsoft Teams client";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # The prebuilt libwebrtc that vendor/webrtc-sys links: WEBRTC_TAG of the webrtc-sys-build
    # version in Cargo.lock. .github/workflows/flake.yml keeps the tag in step.
    libwebrtc-x86_64-linux = {
      url = "https://github.com/livekit/rust-sdks/releases/download/webrtc-89d790b/webrtc-linux-x64-release.zip";
      flake = false;
    };
    libwebrtc-aarch64-linux = {
      url = "https://github.com/livekit/rust-sdks/releases/download/webrtc-89d790b/webrtc-linux-arm64-release.zip";
      flake = false;
    };
  };

  outputs =
    { self, nixpkgs, ... }@inputs:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      package =
        pkgs:
        let
          inherit (pkgs) lib rustPlatform;
          llvm = pkgs.llvmPackages_21;
          # The libwebrtc artifact's hermetic libc++ needs clang 21 (check_clang_version in
          # vendor/webrtc-sys/build.rs). cargoBuildHook takes CC, CXX, HOST_CC and the linker
          # from the default stdenv, so it is rebuilt on the clang 21 one.
          cargoBuildHook =
            (pkgs.callPackages "${pkgs.path}/pkgs/build-support/rust/hooks" {
              inherit (llvm) stdenv;
              rust = pkgs.callPackage "${pkgs.path}/pkgs/build-support/rust/lib" {
                inherit (llvm) stdenv;
                pkgsBuildHost = pkgs.pkgsBuildHost // {
                  inherit (llvm) stdenv;
                };
              };
            }).cargoBuildHook;
          lastModified = self.lastModifiedDate or "19700101000000";
          buildDate = "${builtins.substring 0 4 lastModified}-${builtins.substring 4 2 lastModified}-${
            builtins.substring 6 2 lastModified
          }";
          # Loaded with dlopen, so the linker does not put them on the binary's runpath: the
          # window (Wayland, X11, Vulkan or EGL), the call stack (PipeWire, VA-API, DRM/GBM,
          # the X11 capture extensions) and libmpv (`mpv-unwrapped`) for in-app chat video
          # playback. packaging/linux/nfpm.yaml lists the same set.
          runtimeLibraries = with pkgs; [
            vulkan-loader
            libGL
            mesa
            libgbm
            wayland
            libxkbcommon
            libpulseaudio
            alsa-lib
            libva
            libdrm
            pipewire
            libx11
            libxcb
            libxext
            libxfixes
            libxdamage
            libxrandr
            libxcomposite
            fontconfig
            glib
            mpv-unwrapped
          ];
        in
        (rustPlatform.buildRustPackage.override {
          inherit (llvm) stdenv;
          inherit cargoBuildHook;
        })
          {
            pname = "rusty-teams";
            inherit ((builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package) version;
            src = self;

            cargoDeps = rustPlatform.importCargoLock { lockFile = ./Cargo.lock; };
            cargoBuildFlags = [
              "-p"
              "app"
            ];
            doCheck = false;

            nativeBuildInputs = [
              pkgs.pkg-config
              pkgs.mold
              rustPlatform.bindgenHook
            ];
            buildInputs =
              runtimeLibraries
              ++ (with pkgs; [
                aws-lc
                freetype
                sqlite
              ]);

            LK_CUSTOM_WEBRTC = inputs."libwebrtc-${pkgs.stdenv.hostPlatform.system}";

            postInstall = ''
              install -Dm644 packaging/linux/rusty-teams.desktop $out/share/applications/rusty-teams.desktop
              mkdir -p $out/share/icons $out/share/metainfo
              cp -R packaging/linux/hicolor $out/share/icons/
              sed -e "s/@VERSION@/$version/g" -e "s/@DATE@/${buildDate}/g" \
                packaging/linux/rusty-teams.metainfo.xml.in \
                > $out/share/metainfo/io.github.danieldaeschle.RustyTeams.metainfo.xml
            '';

            postFixup = ''
              patchelf --add-rpath ${lib.makeLibraryPath runtimeLibraries} $out/bin/teams
            '';

            meta = {
              description = "A fast, native Microsoft Teams chat client";
              homepage = "https://github.com/danieldaeschle/rusty-teams";
              license = lib.licenses.mit;
              mainProgram = "teams";
              platforms = systems;
            };
          };
    in
    {
      packages = forAllSystems (pkgs: {
        default = package pkgs;
      });

      overlays.default = final: _: {
        rusty-teams = package final;
      };
    };
}
