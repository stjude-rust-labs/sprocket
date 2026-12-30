version 1.4

import "cohort.wdl"

workflow caller {
    call cohort.cohort
}
