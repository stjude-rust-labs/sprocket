version 1.2

task test {
    input {
        env String? x
        env String? z
    }

    env String? y = None

    command <<<
        echo "x=${x-UNSET} y=${y-UNSET} z=${z-UNSET}"
    >>>

    output {
        String out = read_string(stdout())
    }
}
