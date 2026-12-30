version 1.3

struct Person {
    String name
}

task say_hello {
    command <<<
        "Hello, world!"
    >>>
}