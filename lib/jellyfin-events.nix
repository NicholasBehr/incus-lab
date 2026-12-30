# A separate Tailscale grant for each library. The sender never supplies a path.
{
  radarr = {
    port = 8921;
    library = "Movies";
  };
  sonarr = {
    port = 8922;
    library = "TV Shows";
  };
}
