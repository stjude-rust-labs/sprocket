## `input:` is dropped from calls in WDL v1.2+ unless a comment is attached.
version 1.2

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

    call t as t2 { input:  # keep
        a = 1,
    }
}
