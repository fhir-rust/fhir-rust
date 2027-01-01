# fhir-cli — the `fhir` command

Random, valid, reproducible FHIR® test data on the command line: resources,
message Bundles, JSON or NDJSON, for DSTU2 through R5 (and the R6 ballot with
`--features r6`). The generation is the
[`fhir-fake`](https://crates.io/crates/fhir-fake) library.

```sh
brew tap fhir-rust/tap && brew install fhir   # macOS or Linux
winget install fhir                           # Windows, once winget lists it
cargo install fhir-cli                        # anywhere with Rust
```

For Debian and Ubuntu (`apt install fhir`), and what to do while winget does
not list it, see
[INSTALL.md](https://github.com/fhir-rust/fhir-rust/blob/main/INSTALL.md#install-the-fhir-command).

## Usage

```sh
fhir fake Patient                       # one R5 Patient, pretty JSON
fhir fake -n 3 Patient Observation      # three, each a Patient or an Observation
fhir fake -r r4 -n 1000 -f ndjson > r4.ndjson   # bulk-data style file
fhir fake -s 42 --fill 0.9 Encounter    # reproducible, densely populated
fhir fake --message --focus 2           # a FHIR message Bundle
fhir fake --message Patient Encounter   # a message with chosen focus types
fhir types -r r4                          # the 146 resource types R4 defines
fhir releases                             # releases compiled into this build
fhir fake --help                        # every option
```

| Option | Meaning |
| --- | --- |
| `-r, --release` | `r2` `r3` `r4` `r4b` `r5` (default) `r6` |
| `-n, --count` | how many (an array unless `ndjson`) |
| `-s, --seed` | repeat a run exactly; without it each run is different (below) |
| `--fill`, `--max-depth`, `--max-repeat` | how much of each resource is populated |
| `--message`, `--focus` | emit message Bundles |
| `-f, --format` | `pretty` (default), `json`, `ndjson` |
| `-o, --output` | write to a file |
| `-q, --quiet` | don't print the random seed |

Exit status: `0` success (also when `head` closes the pipe), `1` failure, `2`
usage error. `fhir` with no command prints the help and exits `0`.

### Repeat a run

Each run takes a random seed and prints it to stderr, apart from the data:

```sh
$ fhir fake -n 3 Patient > patients.json
fhir: seed 11240679235123550172 (to repeat this run, pass --seed 11240679235123550172 with the same options)
$ fhir fake -n 3 --seed 11240679235123550172 Patient > again.json   # the same bytes
```

The seed repeats a run only with the same options and the same version of
`fhir`. It can be any whole number from 0 to 18446744073709551615.

## The output is test data

Every resource passes the `fhir` model's validation and carries the HL7®
`HTEST` security label and a `synthetic-random` tag. It is structurally
valid, **not clinically plausible**, and contains no realistic personal data.

## Licence

Same as `fhir`: MIT OR Apache-2.0 OR BSD-3-Clause OR GPL-2.0-only OR
GPL-3.0-only OR OGL-UK-3.0 OR CC-BY-SA-4.0. See [LICENSE.md](LICENSE.md).

## Trademarks

HL7®, and FHIR® are the registered trademarks of Health Level Seven
International and their use of these trademarks does not constitute an
endorsement by HL7.
