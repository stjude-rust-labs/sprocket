## `input:` is required before WDL v1.2 and must be kept.
version 1.1

task t {
    input {
        Int a = 0
    }

    command <<<
    >>>
}

workflow test {
    call t { input:
        a = 1,
    }
}
