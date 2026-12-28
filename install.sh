#!/usr/bin/env bash
# Voicy installer
#
# Status: deferred for release.
#
# When released, this script sets up everything in one step: it checks system
# dependencies, builds the core and all adapters, downloads the default
# models, installs the binaries and Python workers, and registers the
# voicyd user service.
#
# Intended usage:
#
#   curl -fsSL https://raw.githubusercontent.com/rithikrathan/voicy/master/install.sh | bash
#
# The full installer implementation lands with the first release. Until then,
# follow the manual installation steps in README.md, section 3.2.

set -e

echo "Voicy installer"
echo ""
echo "This installer is deferred for release. When released, the following"
echo "command downloads and runs the full setup, which installs everything:"
echo ""
echo "  curl -fsSL https://raw.githubusercontent.com/rithikrathan/voicy/master/install.sh | bash"
echo ""
echo "For now, install manually from source. See README.md:"
echo "  - Section 3.2: build and install the core and all adapters"
echo "  - Section 3.3: register the voicyd user service"
echo "  - Section 4:   configure the daemon and adapters"
echo "  - Section 5:   add models and voices"
