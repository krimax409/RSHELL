# Native Classic: keep unrelated sources out of the Nix rebuild key

This is package-build evidence, not an installed app upgrade or a change to the default branch. The candidate at [`f494461`](https://github.com/krimax409/RSHELL/commit/f4944616995b39222524792d627151c302792d15) retains the source used by the normal executable and explicit GPUI rollback. Its Native-specific Nix input drops only the standalone test fixtures and vendored GPUI renderer: `crates/start-menu/examples`, `crates/rshell-tray-core/examples` and `crates/third-party/gpui-fast-wgpu`. The shared capture path, fonts, configuration, workspaces, locks and complete Native source remain in the key.

## Exactly what the runner tested

[Hosted build and UI job](https://github.com/krimax409/RSHELL/actions/runs/50580424285) on one four-vCPU AMD EPYC 7763 GitHub Actions VM. [Raw package identities, timings and screenshots](https://github.com/krimax409/RSHELL/actions/runs/50580424285/artifacts/17347448984); ZIP SHA-256 `9dc0bba4480c00ff3cbd8bd29a356081fe1666f598fe224952c334b90a35f792`.

- Exact baseline `7dc74d76b138cf703ca1dfffd71fd1031e633bbd` vs. filtered candidate `f4944616995b39222524792d627151c302792d15`. Both have Rust workspace source tree `430b8d2382c14cc4a8a7a5aebecbe43027973b21`.
- Realized both Nix packages on the same VM before timing. Installed executable SHA-256 is identical in both: `ff47a19697dfb7d80b41a678cb88688b6ff54eead83aa0f8cc561e1ae63742ec`. The explicit GPUI derivation is identical between clean inputs. The locked offline Native package/feature graph also matched (162 nodes).
- Copied tracked sources for both states, and added a harmless comment to the private Wayland example. The example alone changed the baseline derivation but not the filtered one. A second harmless edit to the vendored renderer changed the baseline derivation again; the filtered derivation still did not move.
- After both edits, one real offline timed run per arm with already realized dependencies: the baseline rebuilt to a new output and the candidate reused its original installed store output. The rebuilt baseline executable still matched above, byte for byte.

| Same runner, dependencies already in store | Original input | Native-specific input |
| --- | ---: | ---: |
| Real `nix build --offline` after the two irrelevant edits | 221.83 s | 0.05 s |
| Actual Native rebuild | Yes | No |
| Installed Native executable SHA-256 | same | same |

The clock covers the CLI invocation including any rebuild or lookup, not just Cargo. This is measured avoidance of one repeat build, not a cold-build speedup or a result from fresh runner-to-runner transfer. Separate positive controls show an edit in `capture/resample.rs` or `classic_notifications.rs` still invalidates the package. The public source-scope experiment does not narrow the GPUI input, so it remains sensitive to its own code.

Both installed aliases passed private Sway/Pixman `show` (cold), `--no-bar`, `reload`, and actual edge/START/keyboard at 100% and 125%. This smoke has one edge sample per arm and scale; the screenshots, actual event receipts, and successful commands verify function but do not estimate a latency percentile. No physical GPU or Hyprland measurement was made. Do not mix this packaging-only patch with the separate AVX/SNI/font experiments when reproducing the Nix package/ELF identities.

## Interpret with the existing build lanes

- Full Native release tests still include long idle windows, both orders on one VM, real Wayland input from virtual devices, presented frames, pressure, and current use cases. This patch does not change or remove their coverage.
- The quick Rust feedback lane and the Nix artifact reuse path answer different questions. A cold Native compile or a missing cache is not skipped by this input filter. The AVX feature, GPUI rollback validation, and package publication are independent of these **build-key** findings.
- Machine-readable exact receipts are in [`benchmarks/native-classic-build-cache-evidence.json`](../benchmarks/native-classic-build-cache-evidence.json). To repeat, use the workflow at the pinned candidate on a disposable hosted VM, not the live desktop.
