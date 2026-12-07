version 1.4

task say_hello {
    command <<<
        echo "Hello, world!"
    >>>
}

workflow greetings {
    call say_hello
}