version 1.4

task foo {
    meta {
        description: "trivial blank lines galore!"
        help: "I LOVE whitespace"
    }

    parameter_meta {
        one: "an int"
        two: "another int"
    }

    input {
        Int one
        Int two
    }

    command <<<
    >>>

    output {

        Int three = one

        Int four = two

    }

    requirements {

        memory: "4gb"

        disks: "10gb"

    }

    hints {

        shaba: "diba ding dong"

        foo: "bar"

    }
}

workflow bar {
    meta {
        description: "trivial blank lines galore!"
        help: "I LOVE whitespace"
    }

    parameter_meta {
        one: "an int"
        two: "another int"
    }

    input {
        Int one
        Int two
    }

    call foo {
        one,
        two,
    }

    call foo as bibi {
        two = one,
        one = two,
    }

    output {

        Int three = one

        Int four = two

    }
}
