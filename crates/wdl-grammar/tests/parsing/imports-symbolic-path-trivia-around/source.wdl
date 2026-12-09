version 1.4

import
    # comment before path
    openwdl/csvkit # comment after path
    as csv
import openwdl/csvkit#immediately-adjacent-comment
import * from
    # comment before wildcard path
    openwdl/csvkit#trailing-comment
import { sort } from
    # comment before selected path
    openwdl/csvkit # trailing comment

task ok {
    command <<<>>>
}
