version 1.4

## The docs for `Person`
struct Person {
    String name
    ## Unlike `name`, I'm documented!
    Int age
}

workflow main {

    output {
        String s = read_string()
        String sub = sub("a", "b", )
        Float sz = size()
        Person person = Person {}
    }
}
