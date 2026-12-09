version 1.4

import openwdl/
task ok {
    command <<<>>>
}

import openwdl/csvkit/
workflow wf {}

import openwdl /
# comment
struct S {
    Int x
}

import openwdl/ as csv
struct T {
    Int y
}

import openwdl/ task
workflow ok {}

import openwdl/
