# Build the same daemon for the host and the project policy integration test.
{ incus }:
incus.overrideAttrs (old: {
  patches = old.patches ++ [
    ./incus-host-shutdown.patch
    ./incus-render-only.patch
  ];
})
