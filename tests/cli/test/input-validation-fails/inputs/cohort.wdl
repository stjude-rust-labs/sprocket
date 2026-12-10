version 1.4

workflow cohort {
    input {
        Int count = 0
        Int minimum = 1
        Boolean divide = true

        validation {
            count >= minimum: "count is below the minimum"
        }
    }

    output {
        Int result = if divide then 1 / count else count

        validation {
            result != 1: "result must differ from one"
        }
    }
}
