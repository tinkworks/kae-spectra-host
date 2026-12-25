// What mek (tinkworks/mek) checks on a pull request to tinkworks/kae-spectra-host, beside .github/workflows/ci.yml.
// Shadow only: mek posts these checks and nothing requires them; ci.yml's checks stay the required ones.
//
// mek runs this file and the tests on the files as they would be after the merge. For a fork's pull request it runs
// the target branch's copy of this file, and gives it no machine.

await Promise.all([
  // Compiles nothing: these read the repository through GitHub's API.
  repoRules(),
  lockRules(),
  // Every test, src/live.rs with them, on a Linux machine of mek's.
  test(),
  // The same on the owner's Mac: ci.yml only lints the macOS glue. Advisory (shown, not counted) while mek's Mac
  // runner takes no jobs by default (mek's docs/runners.md); drop `advisory` once it does.
  test({ on: "mac", advisory: true }),
]);
