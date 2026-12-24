#!/bin/bash
# Downloads the IHO's S-101 rules, symbols and feature catalogue into s101/iho,
# for `MANX_S101=1 manx` and the tests that need them.
#
# They are the IHO's, with no licence that lets us pass them on, so they stay
# out of the repository (.gitignore).
set -euo pipefail
cd "$(dirname "$0")/.."

pc=d7d05f948a7c0f8e14fa105e3e28eea245dc8872 # Portrayal Catalogue 2.1.0
fc=d0dcb87064bd3fefaaa13f93eb994bb5c93e8a8c # Feature Catalogue 2.1.0

new=s101/iho.new
rm -rf $new
mkdir -p $new
curl -fsSL "https://codeload.github.com/iho-ohi/S-101_Portrayal-Catalogue/tar.gz/$pc" |
  tar xz -C $new --strip-components=2 "S-101_Portrayal-Catalogue-$pc/PortrayalCatalog"
curl -fsSL -o $new/feature_catalogue.xml \
  "https://raw.githubusercontent.com/iho-ohi/S-101-Documentation-and-FC/$fc/S-101FC/version%202.1.0/101_Feature_Catalogue_2.1.0.20260612_Unsigned.xml"
rm -rf s101/iho
mv $new s101/iho
echo "S-101 catalogues are in s101/iho"
