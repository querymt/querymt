{
  description = "QueryMT development environment";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay.url = "github:oxalica/rust-overlay";
    flake-parts.url = "github:hercules-ci/flake-parts";
    crane.url = "github:ipetkov/crane";
  };

  outputs = inputs @ {
    self,
    nixpkgs,
    rust-overlay,
    flake-parts,
    crane,
    ...
  }:
    flake-parts.lib.mkFlake {inherit inputs;} {
      systems = ["x86_64-linux" "aarch64-linux" "aarch64-darwin"];
      flake = let
        qmtcodeModule = import ./nix/modules/qmtcode.nix {
          inherit self;
          scope = "nixos";
        };
        qmtcodeHomeModule = import ./nix/modules/qmtcode.nix {
          inherit self;
          scope = "home";
        };
      in {
        nixosModules = {
          qmtcode = qmtcodeModule;
          default = qmtcodeModule;
        };
        homeManagerModules = {
          qmtcode = qmtcodeHomeModule;
          default = qmtcodeHomeModule;
        };
      };
      perSystem = {system, ...}: let
        overlays = [(import rust-overlay)];
        nixpkgsConfig = {
          allowUnfree = true;
        };

        pkgs = import nixpkgs {
          inherit system overlays;
          config = nixpkgsConfig;
        };

        pkgsCuda =
          if pkgs.stdenv.hostPlatform.isLinux
          then
            import nixpkgs {
              inherit system overlays;
              config =
                nixpkgsConfig
                // {
                  cudaSupport = true;
                  # CUDA 13 dropped these capabilities; the cuda shell pins cudaPackages_12.
                  cudaCapabilities = ["5.2" "6.0" "6.1" "7.0" "7.5" "8.0" "8.6"];
                };
            }
          else null;

        rustToolchain = (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml).override {
          extensions = ["rust-src"];
        };

        workspaceCargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
        version = workspaceCargoToml.workspace.package.version;
        # Git metadata is absent in the build sandbox; use the flake source revision.
        sourceRevision = self.shortRev or self.dirtyShortRev or "unknown";

        # ─── Release packages (crane) ──────────────────────────────────────
        # Each app builds in two derivations:
        #   <app>-deps  compiles only the third-party dependencies, from a dummy
        #               workspace (the Cargo.toml files and Cargo.lock, every
        #               source file replaced by an empty stub);
        #   <app>       starts from that target directory and compiles the
        #               workspace crates.
        # The deps derivation changes only with Cargo.toml/Cargo.lock, the
        # toolchain and the arguments below, so a source-only change reuses it
        # from a binary cache. Keep anything that changes per commit (the
        # commit SHA, the embedded dashboard) in `appArgs`, never `depsArgs`.
        # qmt, qmtcode, qmacp and qmcp use nixpkgs' Rust; QueryMT Desktop uses
        # rust-toolchain.toml (its web build needs the wasm32 target).
        craneLib = crane.mkLib pkgs;
        craneLibToolchain = craneLib.overrideToolchain (_: rustToolchain);

        # One hash per Git source in Cargo.lock, keyed by its `source` with
        # %-escapes decoded. When a revision changes, set its entry to
        # pkgs.lib.fakeHash and build to get the new hash.
        cargoGitHashes = {
          "git+https://github.com/huggingface/candle.git?rev=66a8cf184a5a519671454066b1b9efd446ec9f5c#66a8cf184a5a519671454066b1b9efd446ec9f5c" = "sha256-mjBixkm4Yj/2ydvfOHHxBR/0IB8URlZjIyqiLI1/r2A=";
          "git+https://github.com/agentem-ai/izwi?tag=v0.1.0-beta-12#ef039d1051f929dea4e8fa34405415a295b510e9" = "sha256-8O5EuxWuX8ydtTW09any1ufKTaQ//wND3Tmh+usA5Es=";
          "git+https://github.com/querymt/kimi-auth?tag=v0.1.0#6efe8f2712835fe903acb39f2888e2e645533e64" = "sha256-3qDWu5dpBzc94iHYw2EMY8mfi5Oqna0tGncmVJVntfc=";
          "git+https://github.com/querymt/libp2p-iroh.git?branch=iroh_v1#e8fa6c2f0448a1acb40c8a63bafe48c0422053fb" = "sha256-CBhdFcdJOdoY5plDJnlgf0OHUd6Waun+fFPjcONcMJw=";
          "git+https://github.com/querymt/llama-cpp-rs?branch=feat/load-options#f523318c5a9a3a3e2043657638b78cf84d42ef59" = "sha256-uC11cSdYF/EG2lXMGmWxE4jeD+RyruBObwPEod7Y9yU=";
          "git+https://github.com/EricLBuehler/mistral.rs.git?tag=v0.9.5#465191d0b0a7e2432d327b0de06204ab3f94d3a2" = "sha256-3NZGfKyznzb80diu3Va2GwvQKQeQxypJ5JoGyzeA9ak=";
          "git+https://github.com/querymt/similarity.git?branch=tree_sitter_update#3449f8ed7b0fb0da330940f0eb34afad75585b64" = "sha256-xRNa5qpX7DzgKhf0og4QcDFFflHnXKUpg1Ddv5w4v0k=";
          "git+https://github.com/fwcd/tree-sitter-kotlin?rev=d6af96d2e23ef0a8ff5ab512864378cf08fba311#d6af96d2e23ef0a8ff5ab512864378cf08fba311" = "sha256-2tTfYl++2YheRTF5LP8vNKM2WSoW++q1GS+zBjX4tIw=";
          "git+https://github.com/Julian/tree-sitter-lean?rev=f35fa9b1ad3edd22c2b07b61f569a6d9c8e07d6e#f35fa9b1ad3edd22c2b07b61f569a6d9c8e07d6e" = "sha256-jGf+Fb/etKZMISudpKG+a0AS+q8meX29Q6KlRIHZnQY=";
        };

        # Builds one app in the two steps above.
        #   cargoArgs: package, target and feature selection (both steps)
        #   profile:   Cargo profile (both steps)
        #   depsArgs:  derivation attributes both steps need (inputs, RUSTFLAGS)
        #   appArgs:   attributes only the app build gets (per-commit inputs,
        #              install); a key here replaces the same key in depsArgs
        #   extraDummyScript: adds stubs for targets crane does not stub itself
        mkCraneApp = {
          craneLib,
          pname,
          cargoArgs,
          profile ? "release",
          depsArgs ? {},
          appArgs ? {},
          extraDummyScript ? "",
        }: let
          common =
            {
              inherit pname version;
              strictDeps = true;
              cargoVendorDir = craneLib.vendorCargoDeps {
                cargoLock = ./Cargo.lock;
                outputHashes = cargoGitHashes;
              };
              cargoExtraArgs = "--locked ${cargoArgs}";
              CARGO_PROFILE = profile;
              # Tests run in the test-* workflows; crane would run `cargo test`.
              doCheck = false;
            }
            # The `dev` builds below only check that the apps build and start:
            # skip debug info, which makes compiling, linking and storing the
            # target directory slower.
            // pkgs.lib.optionalAttrs (profile == "dev") {CARGO_PROFILE_DEV_DEBUG = "0";}
            // depsArgs;
          cargoArtifacts = craneLib.buildDepsOnly (common
            // {
              dummySrc = craneLib.mkDummySrc {
                src = ./.;
                inherit extraDummyScript;
              };
              # Build only: crane's default also runs `cargo check`, whose
              # artifacts the app build never uses.
              buildPhaseCargoCommand = "cargoWithProfile build ${common.cargoExtraArgs}";
            });
        in
          craneLib.buildPackage (common
            // {
              src = ./.;
              inherit cargoArtifacts;
            }
            // appArgs);

        # typeshare 1.13.4 labels non-compilable sample output as a Rust doctest.
        # Keep its tests enabled and mark only that output example as text.
        patchedTypeshare = pkgs.typeshare.overrideAttrs (oldAttrs: {
          postPatch =
            (oldAttrs.postPatch or "")
            + ''
              substituteInPlace core/src/language/mod.rs \
                --replace-fail $'/// ```rust\n    /// /// Generated type representing' \
                  $'/// ```text\n    /// /// Generated type representing'
            '';
        });

        # Dev shells only. The packages below list just what their builds use,
        # so CI does not download or compile shell tools (typeshare above is
        # patched, so nothing caches it) for every package build.
        commonInputs = with pkgs; [
          rustToolchain
          openssl
          openspec
          cmake
          ninja
          gnumake
          nodejs
          dbus
          clang
          llvmPackages.libclang
          rust-bindgen
          pkg-config
          patchedTypeshare
          libgcc
          gdb
        ];

        # Native build tools of the CLI apps: the bundled C libraries (aws-lc,
        # zstd, sqlite) build with cc/cmake. No -sys crate in their graphs uses
        # bindgen, OpenSSL or libdbus (zbus is pure Rust).
        cliDepsArgs.nativeBuildInputs = [pkgs.pkg-config pkgs.cmake];

        # wasm-bindgen CLI for the wasm builds (crates/querymt-gpui/web/build.sh).
        # Must match the `wasm-bindgen` crate version in Cargo.lock exactly
        # (querymt-gpui pins `=0.2.130`). Bump version + hashes together.
        wasmBindgenCli = pkgs.buildWasmBindgenCli rec {
          src = pkgs.fetchCrate {
            pname = "wasm-bindgen-cli";
            version = "0.2.130";
            hash = "sha256-9Og1O/6/VC3sc5hBjoIWBErmLW2UHGMsTQO+6+m/dng=";
          };
          cargoDeps = pkgs.rustPlatform.fetchCargoVendor {
            inherit src;
            inherit (src) pname version;
            hash = "sha256-j81sUf1m5yXU4FJfGj7GV+hdqVCV8mRmNb0QIsMCjqw=";
          };
        };

        # ─── QueryMT Desktop (crates/querymt-gpui) ─────────────────────────
        # Libraries GPUI loads at runtime on Linux (dlopen'd, so they must be on
        # LD_LIBRARY_PATH): Vulkan for rendering, Wayland/X11 for windowing,
        # xkbcommon for keyboard, fontconfig/freetype for text.
        gpuiRuntimeLibs = with pkgs;
          lib.optionals stdenv.hostPlatform.isLinux [
            vulkan-loader
            wayland
            libxkbcommon
            libx11
            libxcb
            libxcursor
            libxrandr
            libxi
            fontconfig
            freetype
          ];
        gpuiBuildLibs = gpuiRuntimeLibs ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [pkgs.alsa-lib pkgs.zstd];

        # crates/querymt-gpui/build.rs embeds pinned IBM Plex fonts and downloads
        # them when its cache is empty. The Nix sandbox has no network, so
        # pre-fetch the same files (same revision and SHA-256 as build.rs) into
        # the cache layout it reads: `$QMT_FONT_CACHE/<revision>/<file>`.
        plexRevision = "383c681f015ed2626e919ec4e3cca16ccc204e9d";
        plexFonts = [
          ["Sans" "IBMPlexSans-Regular.ttf" "975dcda37d80f038dcd143c22e33ca2d97a0cc5a929aace1c749153b0fe1afa5"]
          ["Sans" "IBMPlexSans-Medium.ttf" "331c8639d7598b2cde62a911a71db195e30cb655cd6bdf2e324a7e984955f907"]
          ["Sans" "IBMPlexSans-SemiBold.ttf" "a20caf8286023a6a7a85e40b1d2a4ae9fc3e3b1f9eda8f4c542dd4986af67bb1"]
          ["Sans" "IBMPlexSans-Bold.ttf" "9e6c74a889a700d707613d24548fe4ffa6bc59559a0689d2cf9e133bdcdafb2f"]
          ["Mono" "IBMPlexMono-Regular.ttf" "fe11304a5fe956d5744e9b6a246cc83d90425245e75a62230044966ca96a7f50"]
        ];
        plexFontCache = pkgs.linkFarm "querymt-gpui-font-cache" (map (font: let
            family = builtins.elemAt font 0;
            name = builtins.elemAt font 1;
          in {
            name = "${plexRevision}/${name}";
            path = pkgs.fetchurl {
              url = "https://raw.githubusercontent.com/IBM/plex/${plexRevision}/IBM-Plex-${family}/fonts/complete/ttf/${name}";
              sha256 = builtins.elemAt font 2;
            };
          })
          plexFonts);

        gpuiDesktopItem = pkgs.makeDesktopItem {
          name = "querymt-gpui";
          desktopName = "QueryMT";
          comment = "Native desktop control center for QueryMT";
          exec = "querymt-gpui %U";
          icon = "querymt-gpui";
          categories = ["Development"];
          # Matches the window's `app_id` so the shell groups it with this entry.
          startupWMClass = "querymt-gpui";
        };

        # build.rs of querymt-gpui writes into its font cache, so give it a
        # writable copy of the pre-fetched fonts.
        gpuiFontSetup = ''
          export QMT_FONT_CACHE="$TMPDIR/qmt-fonts"
          cp -rL ${plexFontCache} "$QMT_FONT_CACHE"
          chmod -R u+w "$QMT_FONT_CACHE"
          export CARGO_NET_OFFLINE=true
        '';

        # The five apps and the dashboard they embed, in one of two modes:
        #   mkApps false  release builds (`packages`): what users install and
        #                 nix-cache.yml pushes to Cachix
        #   mkApps true   unoptimized builds (`legacyPackages.dev`, run as
        #                 `nix run .#dev.qmtcode`): the same derivations with
        #                 Cargo's `dev` profile. .github/workflows/nix.yml uses
        #                 them to check that every app builds and starts, which
        #                 is what can break in Nix (Git hashes, native libraries
        #                 in the sandbox, linking), in a fraction of the time.
        mkApps = dev: let
          # Profile for each build, and its directory under target/.
          profileFor = release:
            if dev
            then "dev"
            else release;
          profileDir = release:
            if dev
            then "debug"
            else release;

          # Standalone ACP/MCP client binaries (crates/qmacp, crates/qmcp). They
          # do not use the agent stack, so they need no dashboard setup.
          # Tested by .github/workflows/test-qmacp.yml.
          mkAcpClient = {
            name,
            shaVar,
          }:
            mkCraneApp {
              inherit craneLib;
              pname = name;
              cargoArgs = "-p ${name} --bin ${name}";
              profile = profileFor "release";
              depsArgs = cliDepsArgs;
              appArgs = {
                env.${shaVar} = sourceRevision;
                meta.mainProgram = name;
              };
            };

          # Built with craneLibToolchain (rust-toolchain.toml), which includes
          # wasm32-unknown-unknown; nixpkgs' rustc has no wasm32 standard library.
          # Tested by .github/workflows/test-gpui.yml (GPUI tests need a display
          # stack the sandbox does not have).
          querymtGpui = mkCraneApp {
            craneLib = craneLibToolchain;
            pname = "querymt-gpui";
            cargoArgs = "-p querymt-gpui --bin querymt-gpui";
            # The workspace profile for the desktop app (size over speed), as in
            # .github/workflows/build.yml.
            profile = profileFor "release-gpui";
            depsArgs = {
              nativeBuildInputs = [pkgs.pkg-config];
              buildInputs = gpuiBuildLibs;
              # rustToolchain carries rust-src, so rustc records real std source
              # paths (`${rustToolchain}/lib/rustlib/src/...`) in panic locations
              # instead of `/rustc/<hash>/...`. Those strings made the whole
              # toolchain (~2.3G with rust-docs and gcc) a runtime dependency of
              # the binary. Remap them (disallowedReferences below fails the build
              # if a reference comes back). Both steps need the same RUSTFLAGS, or
              # Cargo recompiles every dependency.
              RUSTFLAGS = "--remap-path-prefix=${rustToolchain}=/rust-toolchain";
            };
            appArgs = {
              # Hooks only besides pkg-config: other packages here could change
              # PKG_CONFIG_PATH and make Cargo rebuild the -sys crates.
              nativeBuildInputs = with pkgs; [pkg-config makeWrapper copyDesktopItems];
              desktopItems = [gpuiDesktopItem];
              env.QMT_GIT_SHA = sourceRevision;
              preBuild = gpuiFontSetup;
              disallowedReferences = [rustToolchain];
              doNotPostBuildInstallCargoBinaries = true;
              installPhaseCommand = ''
                install -Dm755 "''${CARGO_TARGET_DIR:-target}/${profileDir "release-gpui"}/querymt-gpui" $out/bin/querymt-gpui
                # The packaged app icon (orange tile, white cells), as in
                # scripts/package/linux.sh. Not assets/brand/*.svg: those are the
                # in-app black stencil marks, which as a `scalable` icon would win
                # over every PNG size and show a black glyph in the dock.
                icons=crates/querymt-gpui/packaging/icons
                for size in 16 24 32 48; do
                  install -Dm644 $icons/''${size}x''${size}.png \
                    $out/share/icons/hicolor/''${size}x''${size}/apps/querymt-gpui.png
                done
                install -Dm644 $icons/128x128@2x.png \
                  $out/share/icons/hicolor/256x256/apps/querymt-gpui.png
                install -Dm644 $icons/icon.png \
                  $out/share/icons/hicolor/512x512/apps/querymt-gpui.png
              '';

              # GPUI dlopens Vulkan, Wayland/X11 and xkbcommon at runtime.
              postFixup = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
                wrapProgram $out/bin/querymt-gpui \
                  --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath gpuiRuntimeLibs}"
              '';

              meta = {
                description = "QueryMT Desktop: the GPUI desktop client for QueryMT agents";
                homepage = "https://github.com/querymt/querymt";
                license = pkgs.lib.licenses.mit;
                mainProgram = "querymt-gpui";
                platforms = pkgs.lib.platforms.linux ++ pkgs.lib.platforms.darwin;
              };
            };
          };

          # QueryMT Desktop web: crates/querymt-gpui for wasm32-unknown-unknown
          # with the release-gpui-web profile, the same steps as
          # crates/querymt-gpui/web/build.sh --release. qmtcode embeds it for
          # `--dashboard` (QMT_UI_DIST below). The dev build skips wasm-opt.
          gpuiWebCargoArgs = "-p querymt-gpui --bin querymt-gpui --target wasm32-unknown-unknown";
          querymtGpuiWeb = mkCraneApp {
            craneLib = craneLibToolchain;
            pname = "querymt-gpui-web";
            cargoArgs = gpuiWebCargoArgs;
            profile = profileFor "release-gpui-web";
            appArgs = {
              nativeBuildInputs = [wasmBindgenCli pkgs.binaryen];
              preBuild = gpuiFontSetup;
              doNotPostBuildInstallCargoBinaries = true;
              buildPhaseCargoCommand =
                ''
                  cargoWithProfile build --locked ${gpuiWebCargoArgs}
                  mkdir -p dist
                  wasm-bindgen --target web --no-typescript --out-name querymt_gpui --out-dir dist \
                    "''${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/${profileDir "release-gpui-web"}/querymt-gpui.wasm"
                ''
                + pkgs.lib.optionalString (!dev) ''
                  wasm-opt -Oz --strip-debug --strip-producers \
                    --enable-threads --enable-bulk-memory --enable-nontrapping-float-to-int \
                    --enable-sign-ext --enable-mutable-globals --enable-reference-types \
                    dist/querymt_gpui_bg.wasm -o dist/querymt_gpui_bg.wasm
                ''
                + ''
                  cp crates/querymt-gpui/web/index.html dist/
                '';
              installPhaseCommand = ''
                mkdir -p $out
                cp -R dist/. $out/
              '';
            };
          };
        in {
          querymt-gpui-web = querymtGpuiWeb;
          querymt-gpui = querymtGpui;

          qmtcode = mkCraneApp {
            inherit craneLib;
            pname = "qmtcode";
            cargoArgs = "-p querymt-agent --example qmtcode --features dashboard,oauth,zbus-secret-service,systemd-credentials,remote";
            profile = profileFor "release";
            # crane stubs src/ targets only; qmtcode is an auto-discovered
            # example, so give the dummy workspace a stub for it too. The deps
            # step then also compiles the dev-dependencies examples link.
            extraDummyScript = ''
              mkdir -p $out/crates/agent/examples
              echo 'fn main() {}' > $out/crates/agent/examples/qmtcode.rs
            '';
            depsArgs = cliDepsArgs;
            appArgs = {
              # The dashboard embeds QueryMT Desktop web, built above.
              QMT_UI_DIST = "${querymtGpuiWeb}";
              env.QMT_GIT_SHA = sourceRevision;
              doNotPostBuildInstallCargoBinaries = true;
              installPhaseCommand = ''
                install -Dm755 "''${CARGO_TARGET_DIR:-target}/${profileDir "release"}/examples/qmtcode" $out/bin/qmtcode
              '';
              meta.mainProgram = "qmtcode";
            };
          };

          qmt = mkCraneApp {
            inherit craneLib;
            pname = "qmt";
            cargoArgs = "-p querymt-cli --bin qmt --features zbus-secret-service,systemd-credentials";
            profile = profileFor "release";
            depsArgs = cliDepsArgs;
            appArgs = {
              env.QMT_GIT_SHA = sourceRevision;
              meta.mainProgram = "qmt";
            };
          };

          qmacp = mkAcpClient {
            name = "qmacp";
            shaVar = "QMACP_GIT_SHA";
          };
          qmcp = mkAcpClient {
            name = "qmcp";
            shaVar = "QMCP_GIT_SHA";
          };
        };
      in {
        packages =
          mkApps false
          // {
            default = self.packages.${system}.qmt;
          };

        # Unoptimized builds for CI checks; see mkApps.
        legacyPackages.dev = mkApps true;

        apps = {
          qmtcode = {
            type = "app";
            program = "${self.packages.${system}.qmtcode}/bin/qmtcode";
          };
          qmt = {
            type = "app";
            program = "${self.packages.${system}.qmt}/bin/qmt";
          };
          qmacp = {
            type = "app";
            program = "${self.packages.${system}.qmacp}/bin/qmacp";
          };
          qmcp = {
            type = "app";
            program = "${self.packages.${system}.qmcp}/bin/qmcp";
          };
          querymt-gpui = {
            type = "app";
            program = "${self.packages.${system}.querymt-gpui}/bin/querymt-gpui";
          };
        };

        devShells =
          {
            default = pkgs.mkShell {
              # wasm-bindgen-cli must match the locked wasm-bindgen crate (0.2.130) exactly.
              # The GPUI libraries let `cargo run -p querymt-gpui` work on Linux;
              # miniserve serves the desktop app's web build.
              buildInputs =
                commonInputs
                ++ gpuiBuildLibs
                ++ [
                  pkgs.binaryen
                  pkgs.miniserve
                  wasmBindgenCli
                ];

              LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath gpuiRuntimeLibs;

              shellHook =
                /*
                bash
                */
                ''
                  export LIBCLANG_PATH="${pkgs.llvmPackages.libclang.lib}/lib"
                  export PS1="(env:querymt) $PS1"
                '';
            };
          }
          // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
            vulkan = pkgs.mkShell {
              buildInputs = commonInputs ++ (with pkgs; [vulkan-loader]);

              shellHook =
                /*
                bash
                */
                ''
                  export LIBCLANG_PATH="${pkgs.llvmPackages.libclang.lib}/lib"
                  export LIBRARY_PATH="/run/opengl-driver/lib:${pkgs.lib.makeLibraryPath (with pkgs; [gcc.cc.lib vulkan-loader])}:$LIBRARY_PATH"
                  export LD_LIBRARY_PATH="/run/opengl-driver/lib:${pkgs.lib.makeLibraryPath (with pkgs; [gcc.cc.lib vulkan-loader])}:$LD_LIBRARY_PATH"

                  export PS1="(env:querymt-vulkan) $PS1"
                '';
            };

            cuda = pkgsCuda.mkShell {
              buildInputs =
                commonInputs
                ++ (with pkgsCuda; [
                  cudaPackages_12.cudatoolkit
                  cudaPackages_12.libcublas.static
                ]);

              shellHook =
                /*
                bash
                */
                ''
                  export LIBCLANG_PATH="${pkgsCuda.llvmPackages.libclang.lib}/lib"
                  export CUDA_PATH="${pkgsCuda.cudaPackages_12.cudatoolkit}"
                  export LIBRARY_PATH="/run/opengl-driver/lib:${pkgsCuda.lib.makeLibraryPath (with pkgsCuda; [gcc.cc.lib cudaPackages_12.cudatoolkit])}:$LIBRARY_PATH"
                  export LD_LIBRARY_PATH="/run/opengl-driver/lib:${pkgsCuda.lib.makeLibraryPath (with pkgsCuda; [gcc.cc.lib cudaPackages_12.cudatoolkit])}:$LD_LIBRARY_PATH"
                  export RUSTFLAGS="-L native=$CUDA_PATH/lib -L native=${pkgsCuda.cudaPackages_12.libcublas.static}/lib"

                  export PS1="(env:querymt-cuda) $PS1"
                '';
            };
          };

        checks = pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          qmtcode-service-module = import ./nix/checks/qmtcode-service.nix {
            inherit pkgs self system;
          };
        };
      };
    };
}
