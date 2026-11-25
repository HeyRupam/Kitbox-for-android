# Keep what Rust calls by name.
#
# Most of these classes are never called from Kotlin at all. Rust reaches them
# over JNI, asking the application's class loader for a class by its string
# name and then for a static method by its string name. R8 cannot see a call
# site that lives in a Rust string literal, so left to itself it renames the
# methods to `a` and `b` — and the class survives, which makes the failure
# worse, because `loadClass` succeeds and `call_static_method` is the thing
# that fails, at runtime, in a release build only.
#
# Checked rather than assumed: the first release APK built here had
# `Sharing`, `Publishing` and `Network` in the dex and no `shareFile`,
# `publish` or `cost` anywhere in it.
-keep class com.kitbox.android.Sharing { public static *; }
-keep class com.kitbox.android.Publishing { public static *; }
-keep class com.kitbox.android.Network { public static *; }
# The exception, and the only line here that is not load-bearing: `Incoming`
# is called from `MainActivity`, so R8 can see it perfectly well. Rust never
# names it - it reads the file `Incoming` wrote. Kept anyway, because the next
# person to reach it from Rust should find the line already there.
-keep class com.kitbox.android.Incoming { public static *; }
# Added late, and it had already been missed once: `Printing` arrived with the
# HTML tools after this list was written and checked, so the release build
# would have renamed `toPdf` and `toImage` and failed on the one build nobody
# here runs. A new class reached from Rust needs a line here the same day.
-keep class com.kitbox.android.Printing { public static *; }

# Line numbers in a crash report from a release build, which is the only
# build anybody else will ever run. Without this a stack trace is a list of
# `a.a.a` with no line to look at; `-renamesourcefileattribute` keeps the
# file names themselves obfuscated.
-keepattributes SourceFile,LineNumberTable
-renamesourcefileattribute SourceFile
