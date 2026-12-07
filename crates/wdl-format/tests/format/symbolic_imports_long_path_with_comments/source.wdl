version 1.4

import # before the path
openwdl/very/long/nested/module/path/that/definitely/exceeds/the/max/line/length/csvkit # after the path
as csv
import { Foo } from                    # before the path, after very weird whitespace
          openwdl/very/long/nested/module/path/that/definitely/exceeds/the/max/line/length/csvkit # and then some more weirdo space
# preceding the path
import
openwdl/very/long/nested/module/path/that/definitely/exceeds/the/max/line/length/csvkit
workflow test {}
