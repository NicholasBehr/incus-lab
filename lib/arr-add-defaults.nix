# Add New options live in the browser, not the manager database. Apply the
# fallback only to that form, before upstream builds its hashed UI assets.
{
  lib,
  radarr,
  sonarr,
}:
role:
let
  movie = role == "radarr";
  package = { inherit radarr sonarr; }.${role};
  form =
    if movie then
      "AddMovie/AddNewMovie/AddNewMovieModalContent.js"
    else
      "AddSeries/AddNewSeries/AddNewSeriesModalContent.tsx";
  preferred = if movie then "UHD Bluray + WEB" else "WEB-1080p";
in
package.overrideAttrs (old: {
  patches = (old.patches or [ ]) ++ [ ./arr-add-profile.patch ];
  postPatch =
    (old.postPatch or "")
    + ''
      substituteInPlace frontend/src/${form} \
        --replace-fail 'name="qualityProfileId"' 'name="qualityProfileId" preferredProfile="${preferred}"'
    ''
    + lib.optionalString (!movie) ''
      substituteInPlace frontend/src/AddSeries/addSeriesOptionsStore.ts \
        --replace-fail 'searchForMissingEpisodes: false,' 'searchForMissingEpisodes: true,'
    '';
})
