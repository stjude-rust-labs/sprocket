version 1.4

workflow not_an_array {
    # The iterable is not an array, so analysis infers `Union` as the element
    # type and no hint should be emitted.
    scatter (bad in 1) {
        Int copied = 1
    }
}
