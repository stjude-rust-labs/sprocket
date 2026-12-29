#@ except: UnusedDeclaration, UnusedInput

## This is a test that `DeprecatedObject` does not warn on an `object` literal
## bound to a struct declaration before WDL 1.1, as struct literal syntax was
## only introduced in 1.1 and there is no alternative to suggest.

version 1.0

struct Person {
    String name
    Int age
}

workflow test {
    meta {}

    Person person = object {
        name: "Jimmy",
        age: 55,
    }
}
