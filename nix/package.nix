{ lib
, rustPlatform
, pkg-config
, makeWrapper
, desktop-file-utils
, fontconfig
, libxkbcommon
, wayland
, libx11
, libxcursor
, libxi
, libnotify
}:

rustPlatform.buildRustPackage {
  pname = "superstrike-control";
  version = (lib.importTOML ../Cargo.toml).package.version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml ../Cargo.lock ../build.rs ../src ../ui ../tests ../packaging ../docs
      ../README.md ../CHANGELOG.md ../LICENSE ../NOTICE
    ];
  };
  cargoLock.lockFile = ../Cargo.lock;

  nativeBuildInputs = [ pkg-config makeWrapper ];
  buildInputs = [ fontconfig ];
  nativeCheckInputs = [ desktop-file-utils ];

  postInstall = ''
    sh packaging/install-files.sh "" "$out" -
  '';

  # the window library loads these while running
  postFixup = ''
    wrapProgram $out/bin/superstrike-gui \
      --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath [ fontconfig libxkbcommon wayland libx11 libxcursor libxi ]} \
      --prefix PATH : ${lib.makeBinPath [ libnotify ]}
  '';

  meta = {
    description = "Click feel, DPI and polling rate for the Logitech G PRO X2/X3 SUPERSTRIKE (GUI, tray and command line)";
    homepage = "https://github.com/SHAHEII/superstrike-control-linux";
    license = lib.licenses.gpl3Only;
    platforms = lib.platforms.linux;
    mainProgram = "superstrike-gui";
  };
}
