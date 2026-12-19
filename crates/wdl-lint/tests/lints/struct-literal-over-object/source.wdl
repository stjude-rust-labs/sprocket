#@ except: BashSetSyntax, RequirementsSection, MetaSections, InputName, OutputName, DeclarationName, EmptyOutputs, MissingParameterMeta, StructOverMap

version 1.4

struct Person {
    String name
    Int age
}

task flagged {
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

    command <<<>>>

    output {
        Person from_output = object {
            name: "Bob",
            age: 40,
        }
    }
}

task not_flagged {
    input {
        # Already a struct literal.
        Person struct_literal = Person {
            name: "Jimmy",
            age: 55,
        }
        # No initializer to check.
        Person unbound
        # `DeprecatedObject` covers a declaration typed `Object`.
        Object plain_object = object {
            name: "Jimmy",
        }
        # Not an object literal.
        Person copied = struct_literal
    }

    command <<<>>>

    output {
        Person echoed = copied
    }
}
