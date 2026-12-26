{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };
    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [ "x86_64-linux" ];

      imports = [ inputs.treefmt-nix.flakeModule ];

      perSystem =
        { config, system, ... }:
        let
          overlay =
            final: prev:
            let
              overhearNodejs = prev.nodejs_24;
              overhearPnpm = prev.pnpm.override { nodejs-slim = prev.nodejs-slim_24; };
              rustToolchain = prev.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

              # Pretrained april-asr acoustic/language model. Shares the exact URL and hash
              # with nixpkgs livecaptions overlays so existing Nix store entries are reused.
              april-model = final.fetchurl {
                url = "https://april.sapples.net/april-english-dev-01110_en.april";
                hash = "sha256-d+uV0PpPdwijfoaMImUwHubELcsl5jymPuo9nLrbwfM=";
              };

              # Public-domain English-Japanese dictionary (ejdict-hand).
              ejdict = final.fetchzip {
                name = "ejdic-hand";
                stripRoot = false;
                url = "https://github.com/kujirahand/EJDict/releases/download/v2.1.0/ejdic-hand-txt.zip";
                hash = "sha256-x8SSHNNCQooNyclNbjGc6I9BJijGGJz19hvl7x07D3A=";
              };

              ipa-us = final.fetchurl {
                name = "ipa-dict-en-US.txt";
                url = "https://raw.githubusercontent.com/open-dict-data/ipa-dict/43c3570eb3553bdd19fccd2bd0091534889af023/data/en_US.txt";
                hash = "sha256-KvbxVKXDYydfBS0fhazt7zjtGFypdFqkMUvnf2tw3mc=";
              };

              wordnet-ja = final.fetchurl {
                name = "wn-data-jpn.tab";
                url = "https://raw.githubusercontent.com/omwn/omw-data/406bf83b3c507a3d1f26e88252d5d66893fd36bf/wns/jpn/wn-data-jpn.tab";
                hash = "sha256-9H/vsRgkuG2FVsYy9bcUODl6useWd7YHBwzQvcuawhI=";
              };

              # Second-pass whisper.cpp model used to refine finalized april-asr segments with punctuation.
              whisper-model = final.fetchurl {
                name = "ggml-base.en.bin";
                url = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en.bin";
                hash = "sha256-oDd5yG3zMjB19eeWyyzlAp8A7Ihp7uP9+4l6/jbG0AI=";
              };
            in
            {
              inherit
                overhearNodejs
                overhearPnpm
                rustToolchain
                april-model
                whisper-model
                ejdict
                ipa-us
                wordnet-ja
                ;
            };

          pkgs = import inputs.nixpkgs {
            inherit system;
            overlays = [
              inputs.rust-overlay.overlays.default
              overlay
            ];
          };

          # libaprilasr.so is bundled inside nixpkgs livecaptions; link against its lib directory directly.
          aprilLibDir = "${pkgs.livecaptions}/lib";

          desktopItem = pkgs.makeDesktopItem {
            name = "overhear";
            desktopName = "overhear";
            comment = "Turn system audio into subtitles for language learning";
            exec = "overhear";
            icon = "overhear";
            categories = [
              "Education"
              "AudioVideo"
            ];
          };
        in
        {
          packages = import ./nix/package.nix {
            inherit pkgs aprilLibDir desktopItem;
            inherit (inputs) crane;
          };

          checks.package = config.packages.default;

          devShells.default = pkgs.mkShell {
            packages = with pkgs; [
              rustToolchain
              overhearNodejs
              overhearPnpm
              prettier
              cargo-deny
              pkg-config
              pipewire # pw-record (system audio capture)
              sqlite
              wordnet
              whisper-cpp # whisper-server (second-pass ASR refinement)
            ];

            buildInputs = with pkgs; [
              openssl
              sqlite
              dbus # keyring (Secret Service)
              # Tauri (Linux)
              webkitgtk_4_1
              gtk3
              libsoup_3
              glib-networking
              gst_all_1.gstreamer
              gst_all_1.gst-plugins-base
              gst_all_1.gst-plugins-good
              gst_all_1.gst-plugins-bad
              librsvg
              libayatana-appindicator # tray icon (loaded via dlopen)
            ];

            env = {
              APRIL_LIB_DIR = aprilLibDir;
              # WordNet 3.0 dictionary data provided directly by nixpkgs.
              WORDNET_DICT_DIR = "${pkgs.wordnet}/dict";
              WORDNET_JA_PATH = "${pkgs.wordnet-ja}";
              WHISPER_MODEL_PATH = "${pkgs.whisper-model}";
              EJDICT_PATH = "${pkgs.ejdict}/ejdict-hand-utf8.txt";
              IPA_US_PATH = "${pkgs.ipa-us}";
              APRIL_MODEL_PATH = "${pkgs.april-model}";
              # Expose libaprilasr.so and libayatana-appindicator for runtime dynamic loading.
              LD_LIBRARY_PATH = "${aprilLibDir}:${pkgs.libayatana-appindicator}/lib";
            };

            shellHook = ''
              export GIO_EXTRA_MODULES="${pkgs.glib-networking}/lib/gio/modules''${GIO_EXTRA_MODULES:+:$GIO_EXTRA_MODULES}"
            '';
          };

          treefmt = {
            projectRootFile = "flake.nix";
            programs.nixfmt.enable = true;
            programs.rustfmt.enable = true;
            programs.prettier.enable = true;
            settings.global.excludes = [
              "pnpm-lock.yaml"
              "Cargo.lock"
            ];
          };
        };
    };
}
