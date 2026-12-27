# frozen_string_literal: true

require "spec_helper"

RSpec.describe "JSONSchema::Canonical.find_unsatisfiable" do
  def reason_data(reason)
    case reason
    in JSONSchema::Canonical::LiteralReason
      "literal"
    in JSONSchema::Canonical::EmptyReason[cause:]
      ["empty", [cause.pointer, cause.keywords]]
    in JSONSchema::Canonical::ConflictReason[causes:]
      ["conflict", causes.map { |cause| [cause.pointer, cause.keywords] }]
    end
  end

  def reported(schema)
    JSONSchema::Canonical.find_unsatisfiable(schema).transform_values { |reason| reason_data(reason) }
  end

  [
    ["a live document", { "type" => "object", "properties" => { "a" => { "type" => "string" } } }, {}],
    [
      "an unmodeled document",
      { "$defs" => { "I" => { "type" => "integer" } }, "$ref" => "#/$defs/I",
        "dependencies" => {}, "unevaluatedProperties" => false },
      {}
    ],
    ["a literal false", { "properties" => { "a" => false } }, { "/properties/a" => "literal" }],
    [
      "a numeric window nothing falls in",
      { "properties" => { "a" => { "type" => "integer", "minimum" => 5, "maximum" => 3 } } },
      { "/properties/a" => ["empty", ["/properties/a", %w[minimum maximum]]] }
    ],
    [
      "siblings empty beside a reference",
      { "$defs" => { "I" => { "type" => "integer" } }, "$ref" => "#/$defs/I",
        "type" => "string", "enum" => [1] },
      { "" => ["empty", ["", %w[type enum]]] }
    ],
    [
      "an array element no schema accepts",
      { "properties" => { "a" => { "type" => "array", "minItems" => 1, "items" => false } } },
      { "/properties/a" => ["conflict", [["/properties/a", %w[type]], ["/properties/a", %w[items minItems]]]],
        "/properties/a/items" => "literal" }
    ],
    [
      "a reference beside its own negation",
      { "$defs" => { "A" => { "type" => "string" } }, "$ref" => "#/$defs/A",
        "not" => { "$ref" => "#/$defs/A" } },
      { "" => ["conflict", [["/$defs/A", %w[type]], ["", %w[not]]]] }
    ]
  ].each do |label, schema, expected|
    it "names its reason for #{label}" do
      expect(reported(schema)).to eq(expected)
    end
  end

  it "matches a reason by pattern" do
    reasons = JSONSchema::Canonical.find_unsatisfiable(
      { "properties" => { "a" => { "type" => "string", "minLength" => 5, "maxLength" => 2 } } }
    )

    case reasons["/properties/a"]
    in JSONSchema::Canonical::ConflictReason[causes:]
      expect(causes.map { |cause| [cause.pointer, cause.keywords] }).to eq(
        [["/properties/a", %w[type]], ["/properties/a", %w[minLength maxLength]]]
      )
    end
  end

  it "names why each branch fails" do
    schema = { "type" => "string", "minLength" => 5,
               "anyOf" => [{ "type" => "integer" }, { "maxLength" => 2 }, false] }
    branches = JSONSchema::Canonical.find_unsatisfiable_branches(schema)

    expect(branches.keys).to eq([""])
    expect(branches[""].transform_values { |reason| reason_data(reason) }).to eq(
      "/anyOf/0" => ["conflict", [["", %w[type]], ["/anyOf/0", %w[type]]]],
      "/anyOf/1" => ["conflict", [["", %w[type]], ["", %w[minLength]], ["/anyOf/1", %w[maxLength]]]],
      "/anyOf/2" => ["empty", ["/anyOf/2", []]]
    )
    expect(reason_data(JSONSchema::Canonical.find_unsatisfiable(schema)["/anyOf/2"])).to eq("literal")
  end

  it "compares causes by value" do
    schema = { "properties" => { "a" => { "type" => "string", "minLength" => 5, "maxLength" => 2 } } }
    left = JSONSchema::Canonical.find_unsatisfiable(schema)["/properties/a"].causes
    right = JSONSchema::Canonical.find_unsatisfiable(schema)["/properties/a"].causes

    expect(left).to eq(right)
    expect(left.first).not_to eq(left.last)
  end

  it "reads a cause as itself" do
    reason = JSONSchema::Canonical.find_unsatisfiable(
      { "properties" => { "a" => { "enum" => [], "unevaluatedProperties" => true } } }
    )["/properties/a"]

    expect(reason.cause.inspect).to eq(
      '#<JSONSchema::Canonical::Cause pointer="/properties/a" keywords=["enum"]>'
    )
  end

  it "renders each reason with what it holds" do
    reasons = JSONSchema::Canonical.find_unsatisfiable(
      {
        "properties" => {
          "a" => false,
          "b" => { "type" => "integer", "minimum" => 5, "maximum" => 3 },
          "c" => { "type" => "string", "minLength" => 5, "maxLength" => 2 }
        }
      }
    )

    expect(reasons.transform_values(&:inspect)).to eq(
      "/properties/a" => "#<JSONSchema::Canonical::LiteralReason>",
      "/properties/b" => "#<JSONSchema::Canonical::EmptyReason cause=#{reasons['/properties/b'].cause.inspect}>",
      "/properties/c" => "#<JSONSchema::Canonical::ConflictReason causes=#{reasons['/properties/c'].causes.inspect}>"
    )
  end

  it "matches a cause by pattern" do
    reason = JSONSchema::Canonical.find_unsatisfiable(
      { "properties" => { "a" => { "type" => "integer", "minimum" => 5, "maximum" => 3 } } }
    )["/properties/a"]

    case reason.cause
    in JSONSchema::Canonical::Cause[pointer:, keywords:] => cause
      expect([pointer, keywords]).to eq(["/properties/a", %w[minimum maximum]])
      expect(cause).not_to eq(pointer)
    end
  end

  it "matches a literal reason by an empty pattern" do
    reason = JSONSchema::Canonical.find_unsatisfiable({ "properties" => { "a" => false } })["/properties/a"]
    expect(reason.deconstruct_keys(nil)).to eq({})
  end

  it "reads the registry" do
    registry = JSONSchema::Registry.new([["https://example.com/int", { "type" => "integer" }]])

    reasons = JSONSchema::Canonical.find_unsatisfiable(
      { "allOf" => [{ "$ref" => "https://example.com/int" }, { "type" => "string" }] },
      registry: registry
    )

    expect(reason_data(reasons[""])).to eq(["conflict", [["/allOf/0", []], ["/allOf/1", %w[type]]]])
  end

  %i[find_unsatisfiable find_unsatisfiable_branches].each do |find|
    it "reports a schema that fails meta-validation from #{find}" do
      expect { JSONSchema::Canonical.public_send(find, { "type" => 1 }) }
        .to raise_error(JSONSchema::ValidationError)
    end

    it "reports a pattern past the compiled size limit from #{find}" do
      expect { JSONSchema::Canonical.public_send(find, { "type" => "string", "pattern" => "^x?.{0,100000}$" }) }
        .to raise_error(JSONSchema::Canonical::InvalidPattern, 'invalid regular expression: "^x?.{0,100000}$"')
    end
  end

  it "reports a reference it cannot resolve" do
    expect { JSONSchema::Canonical.find_unsatisfiable({ "$ref" => "https://example.com/missing" }) }
      .to raise_error(
        JSONSchema::Canonical::CanonicalizationError,
        "Resource 'https://example.com/missing' is not present in a registry and retrieving it failed: " \
        "Default retriever does not fetch resources"
      )
  end
end

RSpec.describe "JSONSchema::Canonical.find_always_valid" do
  [
    ["a boolean schema", true, [""], []],
    ["a keyword beside others", { "type" => "string", "minLength" => 0 }, [], ["/minLength"]],
    ["a property", { "properties" => { "a" => {}, "b" => { "type" => "null" } } }, ["/properties/a"], []],
    ["a keyword over a subschema", { "not" => false }, [""], ["/not"]],
    ["a subschema under a keyword", { "not" => {} }, ["/not"], []],
    ["a property beside one with an invalid pattern",
     { "$schema" => "http://json-schema.org/draft-07/schema#",
       "properties" => { "a" => { "pattern" => "(" }, "b" => {} } },
     ["/properties/b"], []]
  ].each do |description, schema, subschemas, keywords|
    it "finds #{description}" do
      found = JSONSchema::Canonical.find_always_valid(schema)
      expect([found.subschemas, found.keywords]).to eq([subschemas, keywords])
    end
  end

  it "takes options" do
    registry = JSONSchema::Registry.new([["https://example.com/any", { "title" => "Any" }]])

    found = JSONSchema::Canonical.find_always_valid(
      { "properties" => { "a" => { "$ref" => "https://example.com/any" }, "b" => { "format" => "only-ok" } } },
      draft: :draft7,
      validate_formats: true,
      ignore_unknown_formats: true,
      registry: registry
    )

    expect(found.keywords).to eq(["/properties", "/properties/a/$ref", "/properties/b/format"])
  end

  it "reads custom formats" do
    schema = { "anyOf" => [{ "format" => "snowflake" }, { "format" => "int32" }] }
    find = lambda do |formats|
      JSONSchema::Canonical.find_always_valid(
        schema, formats: formats, validate_formats: true, ignore_unknown_formats: true
      ).keywords
    end
    snowflake = ->(text) { text.match?(/\A\d+\z/) }
    int32 = JSONSchema.number_format(->(number) { number < 2**31 })

    expect(find.call({ "snowflake" => snowflake })).to eq(["/anyOf", "/anyOf/1/format"])
    expect(find.call({ "int32" => int32 })).to eq(["/anyOf", "/anyOf/0/format"])
    expect(find.call({ "snowflake" => snowflake, "int32" => int32 })).to eq(["/anyOf"])
    expect { find.call({ "int32" => 1 }) }
      .to raise_error(TypeError, "Format checker for 'int32' must be a callable (Proc or Lambda)")
  end

  it "compares by value and matches by pattern" do
    found = JSONSchema::Canonical.find_always_valid({ "minLength" => 0 })

    expect(found).to eq(JSONSchema::Canonical.find_always_valid({ "minLength" => 0 }))
    expect(found).not_to eq(JSONSchema::Canonical.find_always_valid({ "minItems" => 0 }))
    expect(found.inspect).to eq('#<JSONSchema::Canonical::AlwaysValid subschemas=[""] keywords=["/minLength"]>')
    case found
    in JSONSchema::Canonical::AlwaysValid[subschemas:, keywords:]
      expect([subschemas, keywords]).to eq([[""], ["/minLength"]])
    end
  end

  it "reports a schema that fails meta-validation" do
    expect { JSONSchema::Canonical.find_always_valid({ "minLength" => -1 }) }
      .to raise_error(JSONSchema::ValidationError)
  end
end
