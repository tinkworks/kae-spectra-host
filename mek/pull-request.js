// What mek (tinkworks/mek) checks on a pull request to tinkworks/kae-spectra-host, beside .github/workflows/ci.yml.
// Shadow only: mek posts these checks and nothing requires them; ci.yml's checks stay the required ones.
//
// mek runs this file and the tests on the files as they would be after the merge. For a fork's pull request it runs
// the target branch's copy of this file, and gives it no machine.

await Promise.all([
  // Compiles nothing: these read the repository through GitHub's API.
  repoRules(),
  lockRules(),
  // Every test, src/live.rs with them, on a Linux machine of mek's and on the owner's Mac (mek's docs/machines.md
  // and docs/runners.md). ci.yml has no Mac: there the macOS glue is only linted.
  test(),
  test({ on: "mac" }),
]);
