// Blade tokens for the editor shell. PHP inside echoes is highlighted
// by the PHP grammar, not by these rules.
module.exports = grammar({
  name: "blade",
  extras: ($) => [],
  rules: {
    source_file: ($) =>
      repeat(
        choice($.comment, $.raw_echo, $.echo, $.directive, $.text),
      ),

    comment: ($) =>
      token(
        seq(
          "{{--",
          repeat(choice(/[^-]/, /-[^-]/, /--[^}]/)),
          "--}}",
        ),
      ),

    raw_echo: ($) =>
      seq("{!!", optional(field("code", $.raw_code)), "!!}"),

    echo: ($) => seq("{{", optional(field("code", $.code)), "}}"),

    code: ($) => token(repeat1(choice(/[^}]/, /}[^}]/))),

    raw_code: ($) => token(repeat1(choice(/[^!]/, /![^!]/, /!![^}]/))),

    directive: ($) => token(seq("@", /[A-Za-z_][A-Za-z0-9_]*/)),

    text: ($) => token(choice(/[^{@]+/, "{", "@")),
  },
});
