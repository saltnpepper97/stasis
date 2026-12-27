{
  lib,
  rustPlatform,
  buildEnv,
  installShellFiles,
  coreutils,
  dbus,
  gzip,
  version,
}:
let
  # What the tests expect in /bin and /usr/bin, which Nix leaves almost empty.
  testTools = buildEnv {
    name = "stasis-test-tools";
    paths = [
      coreutils
      dbus
      gzip
    ];
    pathsToLink = [ "/bin" ];
  };
in
rustPlatform.buildRustPackage {
  pname = "stasis";
  inherit version;

  src = ../.;
  cargoLock.lockFile = ../Cargo.lock;

  nativeBuildInputs = [ installShellFiles ];
  nativeCheckInputs = [ testTools ];

  # The tests rename a copy of sleep. Nix's own only works under its real name,
  # so they get a small one.
  preCheck = ''
    echo '#include <stdlib.h>
    #include <unistd.h>
    int main(int count, char **args) { return sleep(atoi(args[1])); }' > sleep.c
    $CC sleep.c -o "$NIX_BUILD_TOP/sleep"
    substituteInPlace tests/running.rs \
      --replace-fail '"/usr/bin/sleep"' "\"$NIX_BUILD_TOP/sleep\"" \
      --replace-fail 'PATH=/usr/bin:/bin' 'PATH=${testTools}/bin' \
      --replace-fail '/usr/bin/dbus-send' '${testTools}/bin/dbus-send' \
      --replace-fail '/bin/sleep ' '${testTools}/bin/sleep ' \
      --replace-fail '"/bin/true"' '"${testTools}/bin/true"'
  '';

  postInstall = ''
    installManPage docs/man/stasis.1 docs/man/stasis.5
    install -Dm644 assets/stasis.png $out/share/pixmaps/stasis.png
  '';

  meta = {
    description = "An idle manager for Wayland";
    homepage = "https://github.com/saltnpepper97/stasis";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "stasis";
  };
}
