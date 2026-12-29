version 1.4

workflow scatters {
    input {
        Array[File] files
        Array[Array[Int]] matrix
    }

    scatter (number in [1, 2, 3]) {
        Int doubled = number * 2
    }

    scatter (greeting in ["hello", "world"]) {
        String shouted = "~{greeting}!"
    }

    scatter (row in matrix) {
        scatter (cell in row) {
            Int squared = cell * cell
        }
    }

    scatter (path in files) {
        String name = basename(path)
    }

    scatter (shadowed in [1, 2]) {
        scatter (shadowed in ["a", "b"]) {
            String inner = shadowed
        }
    }
}
