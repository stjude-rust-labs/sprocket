#@ except: UnusedDeclaration, UnusedInput

## This is a test of the `DeprecatedObject` rule for `object` literals that are
## bound to declarations of a struct type.

version 1.1

struct Person {
    String name
    Int age
}

workflow test {
    meta {}

    input {
        Person from_input = object {
            name: "Jimmy",
            age: 55,
        }
    }

    Person private_decl = object {
        name: "Alice",
        age: 30,
    }

    # Already a struct literal, so there is nothing to flag.
    Person struct_literal = Person {
        name: "Bob",
        age: 40,
    }

    # Not a literal at all.
    Person copied = struct_literal

    output {
        Person from_output = object {
            name: "Carol",
            age: 35,
        }

        #@ except: DeprecatedObject
        Person but_this_is_okay = object {
            name: "Dave",
            age: 45,
        }
    }
}
