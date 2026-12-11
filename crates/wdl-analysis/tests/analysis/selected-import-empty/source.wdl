version 1.4

import {} from "lib.wdl"

#@ except: UnusedImport
import { } from "lib.wdl"

# This re-exports `run`. A document importing "source.wdl" can call
# `source.run` even though `main` never calls it here.
import { run } from "lib.wdl"

workflow main {}
