# Fogu libraries

The libraries of the [Fogu](https://github.com/microaitec-deploy/fogulang) package
registry, one folder each. `fogu add <name>` installs them from the site's registry,
which serves the packages published here as GitHub releases.

| library | version | |
|---|---|---|
| [anydoc](anydoc) | 0.2.0 | Convert documents (doc, docx, odt, rtf, epub, pdf, slides, spreadsheets, csv) to Markdown |
| [datascience](datascience) | 0.1.0 | NumPy-style arrays, pandas-style data frames and machine learning |
| [desktop](desktop) | 0.7.1 | Desktop (and mobile) applications whose backend is a Fogu program |
| [face](face) | 0.1.0 | Face detection and recognition |
| [fpga](fpga) | 0.1.0 | FPGA design in Fogu |
| [gpio](gpio) | 0.1.0 | GPIO, PWM, I2C and SPI for the Raspberry Pi |
| [hardware](hardware) | 0.2.0 | Serial ports, Modbus, raw USB and HDMI-CEC |
| [mcu](mcu) | 0.9.1 | Microcontroller firmware in a subset of Fogu |
| [mqtt-broker](mqtt-broker) | 0.1.0 | An MQTT 3.1.1/5 broker inside a Fogu program |
| [robotics](robotics) | 0.2.0 | Buses, sensors, displays, filters, control and motion |
| [supervisor](supervisor) | 0.1.0 | Restarts workers when they end (experimental): strategies, restart limits, trees |

## Publishing a version

1. Set `"version"` in `<name>/fogu.json` and commit.
2. Push a tag `<name>-v<version>`:

   ```sh
   git tag gpio-v0.1.1 && git push origin gpio-v0.1.1
   ```

The `release` workflow packs the folder as `<name>-<version>.tar.gz` (with its
`.sha256`) and attaches it to a release of that tag. Then, on the site's server,
`fogu scripts/sync-libs.fg` picks it up and `systemctl reload fogu-site` serves it.

A package is the library's folder as it is: native libraries and executables in it
(`native/lib/`, `hosts/`, `bin/`) are part of the package.

Releases before this repository existed point at its first commit; their packages
are the ones the registry served.
