version 1.4

task foo {

    input {

        Int one

        Int two

    }

    output {

        Int three = one

        Int four = two

    }

    command <<<
    >>>

    parameter_meta {
        one: "an int"
        two: "another int"
    }

    meta {
        description: "trivial blank lines galore!"
        help: "I LOVE whitespace"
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
    input {

        Int one

        Int two

    }

    output {

        Int three = one

        Int four = two

    }

    meta {
        description: "trivial blank lines galore!"
        help: "I LOVE whitespace"
    }

    call foo {
        one,
        two,
    }

    call foo as bibi {
        two = one,
        one = two,
    }

    parameter_meta {
        one: "an int"
        two: "another int"
    }
}
