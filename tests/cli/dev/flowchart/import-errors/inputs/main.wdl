version 1.1

import "child.wdl" as child

workflow main {
    call child.child
}
