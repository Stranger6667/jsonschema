# frozen_string_literal: true

require "spec_helper"
require "bigdecimal"
require "tempfile"
require "timeout"
require "weakref"
require_relative "support/codegen_backend"

# Keep strong defaults locally, while allowing CI to tune stress-loop counts.
LIFETIME_STRESS_ITERATIONS = Integer(ENV.fetch("JSONSCHEMA_RB_LIFETIME_STRESS_ITERATIONS", "100"))
LIFETIME_GC_ROUNDS = Integer(ENV.fetch("JSONSCHEMA_RB_LIFETIME_GC_ROUNDS", "10"))

RSpec.describe JSONSchema do
  describe ".valid?" do
    it "returns true for valid instance" do
      schema = { "type" => "string" }
      expect(JSONSchema.valid?(schema, "hello")).to be true
    end

    it "returns false for invalid instance" do
      schema = { "type" => "string" }
      expect(JSONSchema.valid?(schema, 42)).to be false
    end

    it "accepts an empty property name" do
      schema = { "required" => [""] }
      expect(JSONSchema.valid?(schema, { "" => 1 })).to be true
      expect(JSONSchema.valid?(schema, { "": 1 })).to be true
      expect(JSONSchema.valid?(schema, { "foo" => 1 })).to be false
    end

    it "rejects 0 alongside -0.0 under uniqueItems" do
      schema = { "uniqueItems" => true }
      expect(JSONSchema.valid?(schema, [0, 1, 2, -0.0])).to be false
      expect(JSONSchema.valid?(schema, [*0..15, -0.0])).to be false
      expect(JSONSchema.valid?(schema, [{ "a" => 0 }, { "a" => 1 }, { "a" => -0.0 }])).to be false
      expect(JSONSchema.valid?(schema, (0..15).map { |i| { "a" => i } } + [{ "a" => -0.0 }])).to be false
    end
  end

  describe ".validate!" do
    it "returns nil for valid instance" do
      schema = { "type" => "string" }
      expect(JSONSchema.validate!(schema, "hello")).to be_nil
    end

    it "raises ValidationError for invalid instance" do
      schema = { "type" => "string" }
      expect { JSONSchema.validate!(schema, 42) }.to raise_error(JSONSchema::ValidationError)
    end

    it "raises ReferencingError for unresolved $ref" do
      schema = { "$ref" => "#/$defs/missing" }
      expect { JSONSchema.validate!(schema, "hello") }.to raise_error(JSONSchema::ReferencingError)
    end
  end

  describe ".each_error" do
    let(:schema) { { "type" => "string" } }

    it "returns empty array for valid instance" do
      errors = JSONSchema.each_error(schema, "hello")
      expect(errors).to eq([])
    end

    it "returns array of errors for invalid instance" do
      errors = JSONSchema.each_error(schema, 42)
      expect(errors.size).to eq(1)
      expect(errors.first).to be_a(JSONSchema::ValidationError)
    end

    it "yields errors when block given" do
      collected = []
      JSONSchema.each_error(schema, 42) { |e| collected << e }
      expect(collected.size).to eq(1)
      expect(collected.first).to be_a(JSONSchema::ValidationError)
    end

    it "returns nil when block given" do
      seen = false
      result = JSONSchema.each_error(schema, 42) { |_error| seen = true }
      expect(result).to be_nil
      expect(seen).to be true
    end

    it "supports early termination with break" do
      # Schema that produces multiple errors
      schema = { "type" => "object", "required" => %w[a b c] }
      collected = []
      JSONSchema.each_error(schema, {}) do |e|
        collected << e
        break if collected.size == 1
      end
      expect(collected.size).to eq(1)
      expect(collected.first).to be_a(JSONSchema::ValidationError)
    end
  end

  describe ".evaluate" do
    it "returns valid evaluation for valid instance" do
      schema = { "type" => "string" }
      eval_result = JSONSchema.evaluate(schema, "hello")
      expect(eval_result.valid?).to be true
      expect(eval_result.errors).to eq([])
    end

    it "returns invalid evaluation for invalid instance" do
      schema = { "type" => "string" }
      eval_result = JSONSchema.evaluate(schema, 42)
      expect(eval_result.valid?).to be false
      expect(eval_result.errors.size).to eq(1)
    end

    {
      "validator" => lambda { |schema, instance|
        JSONSchema.validator_for(schema, mask: "[REDACTED]").evaluate(instance)
      },
      "function" => ->(schema, instance) { JSONSchema.evaluate(schema, instance, mask: "[REDACTED]") },
      "json text" => lambda { |schema, instance|
        JSONSchema::JsonTextValidator.new(schema, mask: "[REDACTED]").evaluate(JSON.generate(instance))
      }
    }.each do |name, evaluate|
      it "masks instance values in outputs from the #{name}" do
        schema = { "properties" => { "password" => { "minLength" => 8 }, "code" => { "type" => "integer" } } }
        evaluation = evaluate.call(schema, { "password" => "secret", "code" => "secret" })
        expect(evaluation.errors.map { |entry| entry[:error] }).to eq(
          ["[REDACTED] is shorter than 8 characters", '[REDACTED] is not of type "integer"']
        )
        [evaluation.list, evaluation.hierarchical].each do |output|
          expect(output.inspect).not_to include("secret")
          expect(output.inspect).to include("[REDACTED]")
        end
      end
    end
  end

  describe "JSONSchema::Canonical::JSON.to_string" do
    it "sorts object keys recursively" do
      value = { "b" => 1, "a" => { "z" => 2, "y" => 3 } }
      expect(JSONSchema::Canonical::JSON.to_string(value)).to eq('{"a":{"y":3,"z":2},"b":1}')
    end

    it "normalizes integer-valued floats and special floats" do
      value = [1.0, 1.5, Float::NAN, Float::INFINITY, -Float::INFINITY]
      expect(JSONSchema::Canonical::JSON.to_string(value)).to eq("[1,1.5,null,null,null]")
    end

    it "normalizes negative zero" do
      expect(JSONSchema::Canonical::JSON.to_string(-0.0)).to eq("0")
    end

    it "serializes large integer-valued floats as integers" do
      value = 1e300
      expect(JSONSchema::Canonical::JSON.to_string(value)).to eq(value.to_i.to_s)
    end

    it "is not affected by Float#to_i monkeypatching" do
      original = Float.instance_method(:to_i)
      begin
        Float.define_method(:to_i) { 42 }
        expect(JSONSchema::Canonical::JSON.to_string(1.0)).to eq("1")
      ensure
        Float.define_method(:to_i, original)
      end
    end

    it "emits plain decimal form for small non-integer floats" do
      expect(JSONSchema::Canonical::JSON.to_string(1e-6)).to eq("0.000001")
      expect(JSONSchema::Canonical::JSON.to_string(1e-7)).to eq("0.0000001")
      expect(JSONSchema::Canonical::JSON.to_string(1.23456789e-7)).to eq("0.000000123456789")
    end

    it "gives equal Float and BigDecimal values one canonical form" do
      require "bigdecimal"
      { "1e-7" => 1e-7, "1e-6" => 1e-6, "1.5" => 1.5, "0.00001" => 1e-5 }.each do |text, float|
        expect(JSONSchema::Canonical::JSON.to_string(float))
          .to eq(JSONSchema::Canonical::JSON.to_string(BigDecimal(text)))
      end
    end

    it "supports BigDecimal values" do
      require "bigdecimal"
      expect(JSONSchema::Canonical::JSON.to_string(BigDecimal("1.0"))).to eq("1")
      expect(JSONSchema::Canonical::JSON.to_string(BigDecimal("1E-2"))).to eq("0.01")
      expect(JSONSchema::Canonical::JSON.to_string(BigDecimal("NaN"))).to eq("null")
    end

    it "is stable for equivalent schemas" do
      schema_a = { "type" => "object", "properties" => { "b" => { "type" => "integer" }, "a" => { "type" => "string" } } }
      schema_b = { "properties" => { "a" => { "type" => "string" }, "b" => { "type" => "integer" } }, "type" => "object" }
      expect(JSONSchema::Canonical::JSON.to_string(schema_a)).to eq(JSONSchema::Canonical::JSON.to_string(schema_b))
    end

    it "normalizes symbol and string keys the same way" do
      expect(JSONSchema::Canonical::JSON.to_string({ type: "string", properties: { name: { type: "string" } } }))
        .to eq(JSONSchema::Canonical::JSON.to_string({ "type" => "string", "properties" => { "name" => { "type" => "string" } } }))
    end

    it "raises for unsupported types" do
      expect { JSONSchema::Canonical::JSON.to_string(Object.new) }.to raise_error(TypeError, /Unsupported type/)
    end

    it "raises TypeError for invalid hash key type" do
      expect { JSONSchema::Canonical::JSON.to_string({ 1 => "value" }) }
        .to raise_error(TypeError, /Hash keys must be strings or symbols/)
    end

    it "raises EncodingError for non-UTF-8 hash keys" do
      key = "\xFF".dup.force_encoding(Encoding::ASCII_8BIT)
      expect { JSONSchema::Canonical::JSON.to_string({ key => 1 }) }
        .to raise_error(EncodingError, /Hash key is not valid UTF-8/)
    end

    it "raises EncodingError for non-UTF-8 string values" do
      value = "\xFF".dup.force_encoding(Encoding::ASCII_8BIT)
      expect { JSONSchema::Canonical::JSON.to_string(value) }
        .to raise_error(EncodingError, /String is not valid UTF-8/)
    end

    [
      ["a symbol that is not valid UTF-8", "\xFF".b.to_sym, EncodingError, "expected utf-8, got ASCII-8BIT"]
    ].each do |label, value, error, message|
      it "raises #{error} for #{label}" do
        expect { JSONSchema::Canonical::JSON.to_string(value) }.to raise_error(error, message)
      end
    end

    it "raises TypeError for duplicate keys after normalization" do
      expect { JSONSchema::Canonical::JSON.to_string({ a: 1, "a" => 2 }) }
        .to raise_error(TypeError, /duplicate keys after normalization/)
    end

    {
      nil => "null",
      [true, false] => "[true,false]",
      :name => '"name"',
      -1e10 => "-10000000000",
      -1e300 => -1e300.to_i.to_s,
      2**70 => "1180591620717411303424",
      -(2**70) => "-1180591620717411303424",
      BigDecimal("1e30") => "1000000000000000000000000000000",
      BigDecimal("-0.0") => "0",
      # More digits than a canonical number writes out
      BigDecimal("-15e2000000") => "-1.5e2000001",
      BigDecimal("15e-2000000") => "1.5e-1999999",
      BigDecimal("Infinity") => "null"
    }.each do |value, expected|
      it "serializes #{value.inspect} as #{expected}" do
        expect(JSONSchema::Canonical::JSON.to_string(value)).to eq(expected)
      end
    end

    it "gives equal Integer and BigDecimal values past the digits a canonical number writes out one canonical form" do
      expect(JSONSchema::Canonical::JSON.to_string(10**(2**20))).to eq("1e1048576")
      expect(JSONSchema::Canonical::JSON.to_string(BigDecimal("1e1048576"))).to eq("1e1048576")
    end

    {
      "arrays" => ->(inner) { [inner] },
      "hashes" => ->(inner) { { "a" => inner } }
    }.each do |label, wrap|
      it "serializes #{label} nested up to the depth limit and raises past it" do
        nested = 255.times.reduce(1) { |inner, _| wrap.call(inner) }
        expect(JSONSchema::Canonical::JSON.to_string(nested)).to eq(JSON.generate(nested, max_nesting: 256))
        expect { JSONSchema::Canonical::JSON.to_string(wrap.call(nested)) }
          .to raise_error(ArgumentError, "Exceeded maximum nesting depth (255)")
      end
    end
  end

  describe "schema values" do
    it "reads a symbol as its name" do
      expect(JSONSchema.valid?({ "type" => :string }, "a")).to be true
      expect(JSONSchema.valid?({ "type" => :string }, 1)).to be false
    end

    [
      ["an unsupported type", Object.new, TypeError, "Unsupported type: 'Object'"],
      ["NaN", Float::NAN, ArgumentError, "Cannot convert NaN or Infinity to JSON"],
      ["a BigDecimal NaN", BigDecimal("NaN"), ArgumentError, "Cannot convert BigDecimal NaN or Infinity to JSON"],
      ["arrays nested past the depth limit", 256.times.reduce(1) { |inner, _| [inner] }, ArgumentError,
       "Exceeded maximum nesting depth (255)"],
      ["hashes nested past the depth limit", 256.times.reduce(1) { |inner, _| { "a" => inner } }, ArgumentError,
       "Exceeded maximum nesting depth (255)"]
    ].each do |label, value, error, message|
      it "raises #{error} for #{label}" do
        expect { JSONSchema.valid?({ "const" => value }, 1) }.to raise_error(error, message)
      end
    end
  end

  describe ".validator_for" do
    it "creates a validator" do
      schema = { "type" => "string" }
      validator = JSONSchema.validator_for(schema)
      expect(validator).to respond_to(:valid?)
      expect(validator).to respond_to(:validate!)
      expect(validator).to respond_to(:each_error)
      expect(validator).to respond_to(:evaluate)
    end

    it "rejects draft keyword argument" do
      schema = { "type" => "string" }
      expect { JSONSchema.validator_for(schema, draft: :draft7) }
        .to raise_error(ArgumentError, /unknown keyword: :draft/)
    end

    it "raises ReferencingError for unresolved $ref" do
      schema = { "$ref" => "#/$defs/missing" }
      expect { JSONSchema.validator_for(schema) }.to raise_error(JSONSchema::ReferencingError)
    end
  end

  describe ".validator_at" do
    let(:uri) { "https://example.com/openapi.json" }
    let(:document) do
      {
        "openapi" => "3.1.0",
        "info" => { "title" => "API", "version" => "1" },
        "paths" => {
          "/users/{id}" => {
            "get" => {
              "responses" => {
                "200" => {
                  "content" => {
                    "application/json" => { "schema" => { "$ref" => "#/components/schemas/User" } }
                  }
                }
              }
            }
          }
        },
        "components" => {
          "schemas" => {
            "User" => { "type" => "object", "required" => ["name"] },
            "Address" => { "type" => "string", "format" => "ipv4" }
          }
        }
      }
    end
    let(:registry) { JSONSchema::Registry.new([], openapi: [[uri, document]]) }
    let(:retrieved) do
      {
        "https://example.com/api.json" => {
          "paths" => { "/users/{id}" => { "schema" => { "$ref" => "#/x-schemas/User" } } },
          "x-schemas" => {
            "User" => { "required" => ["id"], "properties" => { "id" => { "$ref" => "common.json#/$defs/Id" } } }
          }
        },
        "https://example.com/common.json" => { "$defs" => { "Id" => { "type" => "integer" } } }
      }
    end

    it "builds a validator for a Schema Object of an Open API document" do
      validator = described_class.validator_at(
        uri,
        "/paths/~1users~1{id}/get/responses/200/content/application~1json/schema",
        registry: registry
      )
      expect(validator.valid?({ "name" => "Alice" })).to be true
      expect(validator.valid?({})).to be false
    end

    it "applies the options" do
      validator = described_class.validator_at(
        uri, "/components/schemas/Address", registry: registry, validate_formats: true
      )
      expect(validator.valid?("127.0.0.1")).to be true
      expect(validator.valid?("not-an-ipv4")).to be false
    end

    it "builds a validator for a schema of a retrieved resource" do
      validator = described_class.validator_at(
        "https://example.com/api.json", "/paths/~1users~1{id}/schema", retriever: ->(resource) { retrieved.fetch(resource) }
      )
      expect(validator.valid?({ "id" => 1 })).to be true
      expect(validator.valid?({ "id" => "1" })).to be false
      expect(validator.valid?({})).to be false
    end

    it "resolves a relative uri against base_uri" do
      validator = described_class.validator_at(
        "api.json", "/x-schemas/User", retriever: ->(resource) { retrieved.fetch(resource) }, base_uri: "https://example.com/"
      )
      expect(validator.valid?({ "id" => 1 })).to be true
      expect(validator.valid?({ "id" => "1" })).to be false
    end

    it "raises ReferencingError for a pointer that names nothing" do
      expect { described_class.validator_at(uri, "/components/schemas/Missing", registry: registry) }
        .to raise_error(JSONSchema::ReferencingError, "Pointer '/components/schemas/Missing' does not exist")
    end

    it "raises ReferencingError for a pointer outside Schema Objects" do
      expect { described_class.validator_at(uri, "/info", registry: registry) }
        .to raise_error(JSONSchema::ReferencingError, "Pointer '/info' is not in a Schema Object")
    end

    it "raises ReferencingError for a resource that is not retrieved" do
      expect { described_class.validator_at("https://example.com/unknown.json", "", registry: registry, offline: true) }
        .to raise_error(
          JSONSchema::ReferencingError,
          "Resource 'https://example.com/unknown.json' is not present in a registry and retrieving it failed: " \
          "Retrieval is disabled, cannot fetch https://example.com/unknown.json"
        )
    end

    it "raises ArgumentError for a uri with a fragment" do
      expect { described_class.validator_at("#{uri}#/components/schemas/User", "", registry: registry) }
        .to raise_error(
          ArgumentError,
          "URI 'https://example.com/openapi.json#/components/schemas/User' has a fragment. " \
          "Pass the location within the resource as the JSON Pointer"
        )
    end
  end

  describe ".validator_cls_for" do
    it "defaults to Draft202012Validator when no $schema" do
      expect(JSONSchema.validator_cls_for({ "type" => "string" })).to eq(JSONSchema::Draft202012Validator)
    end

    {
      "http://json-schema.org/draft-04/schema#" => JSONSchema::Draft4Validator,
      "http://json-schema.org/draft-06/schema#" => JSONSchema::Draft6Validator,
      "http://json-schema.org/draft-07/schema#" => JSONSchema::Draft7Validator,
      "https://json-schema.org/draft/2019-09/schema" => JSONSchema::Draft201909Validator,
      "https://json-schema.org/draft/2020-12/schema" => JSONSchema::Draft202012Validator
    }.each do |schema_uri, expected_cls|
      it "returns #{expected_cls} for $schema: #{schema_uri.inspect}" do
        schema = { "$schema" => schema_uri, "type" => "string" }
        expect(JSONSchema.validator_cls_for(schema)).to eq(expected_cls)
      end
    end

    it "reads $schema as validator_for does" do
      schema = { "$schema" => :"http://json-schema.org/draft-04/schema#" }
      expect(JSONSchema.validator_cls_for(schema)).to eq(JSONSchema::Draft4Validator)
      expect { JSONSchema.validator_cls_for({ "$schema" => Object.new }) }
        .to raise_error(TypeError, "Unsupported type: 'Object'")
    end

    # `inner` builds on Draft 4, `outer` on `inner`, and `loop` on itself
    custom_meta_schemas = [
      ["https://example.com/inner", { "$schema" => "http://json-schema.org/draft-04/schema#" }],
      ["https://example.com/outer", { "$schema" => "https://example.com/inner" }],
      ["https://example.com/loop", { "$schema" => "https://example.com/loop" }]
    ]

    {
      "a Hash" => ->(schema) { schema },
      "a Hash with Symbol keys" => ->(schema) { schema.transform_keys(&:to_sym) },
      "JSON text" => ->(schema) { JSON.generate(schema) }
    }.each do |form, convert|
      {
        "https://example.com/inner" => JSONSchema::Draft4Validator,
        "https://example.com/inner#" => JSONSchema::Draft4Validator,
        "https://example.com/outer" => JSONSchema::Draft4Validator,
        "http://json-schema.org/draft-07/schema#" => JSONSchema::Draft7Validator
      }.each do |uri, expected_cls|
        it "returns #{expected_cls} for #{form} with $schema: #{uri.inspect} and a registry" do
          registry = JSONSchema::Registry.new(custom_meta_schemas)
          expect(JSONSchema.validator_cls_for(convert.call({ "$schema" => uri }), registry: registry)).to eq(expected_cls)
        end
      end

      {
        "https://example.com/inner" => nil,
        "https://example.com/unknown" => custom_meta_schemas,
        "https://example.com/loop" => custom_meta_schemas
      }.each do |uri, resources|
        it "raises ReferencingError for #{form} with $schema: #{uri.inspect}" do
          registry = resources && JSONSchema::Registry.new(resources)
          expect { JSONSchema.validator_cls_for(convert.call({ "$schema" => uri }), registry: registry) }
            .to raise_error(
              JSONSchema::ReferencingError,
              "Unknown meta-schema: '#{uri}'. Custom meta-schemas must be registered in the registry before use"
            )
        end
      end
    end

    [true, false, nil, 42, [], "true"].each do |input|
      it "defaults to Draft202012Validator for #{input.inspect}" do
        expect(JSONSchema.validator_cls_for(input)).to eq(JSONSchema::Draft202012Validator)
      end
    end

    it "rejects keyword arguments" do
      expect { JSONSchema.validator_cls_for({ "type" => "string" }, draft: :draft7) }
        .to raise_error(ArgumentError)
    end

    it "detects draft from a JSON string without $schema" do
      expect(JSONSchema.validator_cls_for('{"type":"string"}')).to eq(JSONSchema::Draft202012Validator)
    end

    {
      "http://json-schema.org/draft-04/schema#" => JSONSchema::Draft4Validator,
      "http://json-schema.org/draft-06/schema#" => JSONSchema::Draft6Validator,
      "http://json-schema.org/draft-07/schema#" => JSONSchema::Draft7Validator,
      "https://json-schema.org/draft/2019-09/schema" => JSONSchema::Draft201909Validator,
      "https://json-schema.org/draft/2020-12/schema" => JSONSchema::Draft202012Validator
    }.each do |schema_uri, expected_cls|
      it "returns #{expected_cls} for JSON string with $schema: #{schema_uri.inspect}" do
        schema_str = "{\"$schema\":\"#{schema_uri}\"}"
        expect(JSONSchema.validator_cls_for(schema_str)).to eq(expected_cls)
      end
    end

    it "raises ArgumentError for invalid JSON string" do
      expect { JSONSchema.validator_cls_for("not valid json") }
        .to raise_error(ArgumentError, /Invalid JSON string/)
    end
  end
end

RSpec.describe "Reusable validators" do
  # `exclusiveMinimum` is a boolean modifier in Draft 4 and a bound of its own from Draft 6 on.
  {
    JSONSchema::Draft4Validator => { "minimum" => 5, "exclusiveMinimum" => true },
    JSONSchema::Draft6Validator => { "exclusiveMinimum" => 5 },
    JSONSchema::Draft7Validator => { "exclusiveMinimum" => 5 },
    JSONSchema::Draft201909Validator => { "exclusiveMinimum" => 5 },
    JSONSchema::Draft202012Validator => { "exclusiveMinimum" => 5 }
  }.each do |klass, schema|
    describe klass do
      let(:validator) { klass.new(schema) }

      it "reports the same verdict through every method" do
        expect(validator.valid?(6)).to be true
        expect(validator.validate!(6)).to be_nil
        expect(validator.each_error(6).to_a).to eq([])
        expect(validator.evaluate(6).valid?).to be true
      end

      it "reports the same failure through every method" do
        expect(validator.valid?(5)).to be false
        expect { validator.validate!(5) }
          .to raise_error(JSONSchema::ValidationError) { |e| expect(e.kind.name).to eq("exclusiveMinimum") }
        expect(validator.each_error(5).map { |e| e.kind.name }).to eq(["exclusiveMinimum"])
        expect(validator.evaluate(5).valid?).to be false
      end
    end
  end

  describe "#inspect" do
    {
      JSONSchema::Draft4Validator => "Draft4",
      JSONSchema::Draft6Validator => "Draft6",
      JSONSchema::Draft7Validator => "Draft7",
      JSONSchema::Draft201909Validator => "Draft201909",
      JSONSchema::Draft202012Validator => "Draft202012"
    }.each do |klass, name|
      it "shows #{name} for #{klass}" do
        v = klass.new({ "type" => "string" })
        expect(v.inspect).to eq("#<JSONSchema::#{name}Validator>")
      end
    end

    {
      nil => "Draft202012",
      "http://json-schema.org/draft-04/schema#" => "Draft4",
      "http://json-schema.org/draft-06/schema#" => "Draft6",
      "http://json-schema.org/draft-07/schema#" => "Draft7",
      "https://json-schema.org/draft/2019-09/schema" => "Draft201909",
      "https://json-schema.org/draft/2020-12/schema" => "Draft202012"
    }.each do |uri, name|
      it "shows #{name} for validator_for with $schema #{uri.inspect}" do
        schema = uri ? { "$schema" => uri, "type" => "string" } : { "type" => "string" }
        expect(JSONSchema.validator_for(schema).inspect).to eq("#<JSONSchema::#{name}Validator>")
      end
    end
  end

  describe "with keyword arguments via validator_for" do
    it "creates validator with options" do
      schema = { "type" => "string", "format" => "email" }
      validator = JSONSchema.validator_for(schema, validate_formats: true)
      expect(validator.valid?("test@example.com")).to be true
      expect(validator.valid?("invalid")).to be false
    end

    it "accepts mask option" do
      schema = { "type" => "string" }
      validator = JSONSchema.validator_for(schema, mask: "[REDACTED]")
      expect { validator.validate!(42) }.to raise_error(JSONSchema::ValidationError) do |error|
        expect(error.message).to eq('[REDACTED] is not of type "string"')
      end
    end

    it "accepts custom formats" do
      schema = { "type" => "string", "format" => "my-format" }
      my_format = ->(value) { value.end_with?("42!") }
      validator = JSONSchema.validator_for(schema, validate_formats: true, formats: { "my-format" => my_format })
      expect(validator.valid?("foo42!")).to be true
      expect(validator.valid?("foo")).to be false
    end
  end
end

RSpec.describe "Custom formats" do
  it "raises a format checker's error from each_error with a block" do
    validator = JSONSchema.validator_for(
      { "format" => "boom" }, formats: { "boom" => ->(_value) { raise ArgumentError, "boom" } }, validate_formats: true
    )
    expect { validator.each_error("a") { |_error| nil } }.to raise_error(ArgumentError, "boom")
  end

  describe "number formats" do
    int32 = JSONSchema.number_format(->(number) { number.is_a?(Integer) && number.between?(-(2**31), (2**31) - 1) })

    [
      [42, true],
      [2**31, false],
      [1.5, false],
      ["text", true],
      [[2**31], true]
    ].each do |instance, valid|
      it "returns #{valid} for #{instance.inspect}" do
        validator = JSONSchema.validator_for({ "format" => "int32" }, validate_formats: true, formats: { "int32" => int32 })
        expect(validator.valid?(instance)).to be valid
        expect(validator.each_error(instance).empty?).to be valid
      end
    end

    it "passes Ruby numbers to the check" do
      seen = []
      record = JSONSchema.number_format(lambda do |number|
        seen << number
        true
      end)
      validator = JSONSchema.validator_for(
        { "items" => { "format" => "any" } }, validate_formats: true, formats: { "any" => record }
      )
      expect(validator.valid?([1, 1.5, 2**70])).to be true
      expect(seen).to eq([1, 1.5, 2**70])
    end

    it "raises the check's error" do
      fail_check = JSONSchema.number_format(->(_number) { raise ArgumentError, "boom" })
      validator = JSONSchema.validator_for({ "format" => "n" }, validate_formats: true, formats: { "n" => fail_check })
      expect { validator.valid?(1) }.to raise_error(ArgumentError, "boom")
      expect(validator.valid?("text")).to be true
    end

    it "requires a callable" do
      expect { JSONSchema.number_format(42) }.to raise_error(TypeError, "number_format expects a callable (Proc or Lambda)")
    end
  end

  describe ".known_formats" do
    [
      [:draft7, "duration", false],
      [:draft7, "uuid", false],
      [:draft202012, "duration", true],
      [:draft202012, "uuid", true],
      [:draft202012, "idn-hostname", true],
      [:draft202012, "currency", false]
    ].each do |draft, name, listed|
      it "lists #{name} under #{draft}: #{listed}" do
        expect(JSONSchema.known_formats(draft).include?(name)).to be listed
      end
    end

    %i[draft4 draft6 draft7 draft201909 draft202012].each do |draft|
      it "is sorted and unique under #{draft}" do
        names = JSONSchema.known_formats(draft, formats: { "hostname" => ->(_value) { true } })
        expect(names).to eq(names.uniq.sort)
      end
    end

    it "lists registered formats" do
      int32 = JSONSchema.number_format(->(_number) { true })
      names = JSONSchema.known_formats(:draft202012, formats: { "currency" => ->(_value) { true }, "int32" => int32 })
      expect(names).to include("currency", "int32")
    end

    it "rejects an unknown draft" do
      expect { JSONSchema.known_formats(:draft3) }.to raise_error(ArgumentError, /Unknown draft: :draft3/)
    end

    it "requires callables" do
      expect { JSONSchema.known_formats(:draft202012, formats: { "currency" => 42 }) }
        .to raise_error(TypeError, "Format checker for 'currency' must be a callable (Proc or Lambda)")
    end
  end

  describe "with module-level functions" do
    it "validates with custom format" do
      schema = { "type" => "string", "format" => "my-format" }
      my_format = ->(value) { value.end_with?("42!") }
      expect(JSONSchema.valid?(schema, "bar42!", validate_formats: true, formats: { "my-format" => my_format })).to be true
      expect(JSONSchema.valid?(schema, "bar", validate_formats: true, formats: { "my-format" => my_format })).to be false
    end
  end

  describe "with draft-specific validators" do
    it "accepts custom formats" do
      schema = { "type" => "string", "format" => "custom" }
      custom_format = ->(value) { value.start_with?("valid:") }
      validator = JSONSchema::Draft7Validator.new(schema, validate_formats: true, formats: { "custom" => custom_format })
      expect(validator.valid?("valid:data")).to be true
      expect(validator.valid?("invalid")).to be false
    end
  end

  describe "callback lifetime" do
    it "keeps custom format procs alive for validator lifetime" do
      schema = { "type" => "string", "format" => "my-format" }
      checker = ->(value) { value.end_with?("42!") }
      weak_checker = WeakRef.new(checker)

      validator = JSONSchema.validator_for(
        schema,
        validate_formats: true,
        formats: { "my-format" => checker }
      )
      GC.start(full_mark: true, immediate_sweep: true)

      expect(weak_checker.weakref_alive?).to be true
      expect(validator.valid?("foo42!")).to be true
      expect(validator.valid?("foo")).to be false
    end

    it "keeps custom format procs alive during schema compilation" do
      LIFETIME_STRESS_ITERATIONS.times do |iteration|
        observed_alive = nil
        checker = ->(value) { value.end_with?("42!") }
        weak_checker = WeakRef.new(checker)
        formats = { "my-format" => checker }

        retriever = lambda do |_uri|
          formats.clear
          GC.start(full_mark: true, immediate_sweep: true)
          GC.compact if GC.respond_to?(:compact)
          observed_alive = weak_checker.weakref_alive?
          { "type" => "string" }
        end

        validator = JSONSchema.validator_for(
          {
            "allOf" => [
              { "$ref" => "https://example.com/string.json" },
              { "type" => "string", "format" => "my-format" }
            ]
          },
          validate_formats: true,
          formats: formats,
          retriever: retriever
        )

        expect(validator.valid?("foo42!")).to be true
        expect(validator.valid?("foo")).to be false
        expect(observed_alive).to be(true), "format proc was collected on iteration #{iteration}"
      end
    end
  end
end

RSpec.describe JSONSchema::ValidationError do
  it "has message and paths" do
    schema = { "type" => "string" }
    begin
      JSONSchema.validate!(schema, 42)
      raise "Expected ValidationError"
    rescue JSONSchema::ValidationError => e
      expect(e.message).to eq('42 is not of type "string"')
      expect(e.instance_path).to eq([])
      expect(e.schema_path).to eq(["type"])
    end
  end

  describe "#instance" do
    [
      [{ "type" => "array" }, { "a" => [42] }, []],
      [{ "properties" => { "a" => { "type" => "object" } } }, { "a" => [42, "x", nil, 1.5, true, 2**70] }, ["a"]],
      [{ "items" => { "type" => "string" } }, [{ "b" => { "c" => 1 } }], [0]],
      [{ "properties" => { "200" => { "type" => "string" } } }, { "200" => [1] }, ["200"]],
      [{ "properties" => { "a/b~" => { "type" => "string" } } }, { "a/b~" => [1] }, ["a/b~"]]
    ].each do |schema, instance, path|
      it "is the validated object at #{path.inspect}" do
        expected = path.empty? ? instance : instance.dig(*path)
        expect { JSONSchema.validate!(schema, instance) }
          .to raise_error(JSONSchema::ValidationError) { |e|
            expect(e.instance).to equal(expected)
            expect(e.instance_path).to eq(path)
          }
        expect(JSONSchema.each_error(schema, instance).first.instance).to equal(expected)
      end
    end

    # Values Ruby and JSON represent differently keep the JSON form.
    [
      [{ a: 1 }, { "a" => 1 }],
      [[:sym], ["sym"]],
      [[BigDecimal("1.5")], [1.5]]
    ].each do |value, expected|
      it "keeps the JSON form of #{value.inspect}" do
        expect { JSONSchema.validate!({ "properties" => { "a" => { "type" => "string" } } }, { "a" => value }) }
          .to raise_error(JSONSchema::ValidationError) { |e|
            expect(e.instance).to eq(expected)
            expect(e.instance).not_to equal(value)
          }
      end
    end

    # Values JSON cannot hold raise, even when only the error instance carries them.
    [
      ["a string in another encoding", [String.new("\xE9t\xE9", encoding: "ISO-8859-1")], EncodingError,
       /String is not valid UTF-8/],
      ["an unsupported type", [Object.new], TypeError, /Unsupported type: 'Object'/],
      ["an integer hash key", { 1 => 2 }, TypeError, /Hash keys must be strings or symbols/],
      ["an array holding itself", [].tap { |array| array << array }, ArgumentError,
       "Exceeded maximum nesting depth (255)"]
    ].each do |label, value, error, message|
      it "raises #{error} for #{label}" do
        schema = { "properties" => { "a" => { "type" => "string" } } }
        expect { JSONSchema.validate!(schema, { "a" => value }) }.to raise_error(error, message)
        expect { JSONSchema.each_error(schema, { "a" => value }).to_a }.to raise_error(error, message)
      end
    end

    {
      "an unsupported type" => [Object.new, "Unsupported type: 'Object'"],
      "an integer hash key" => [{ 1 => 2 }, "Hash keys must be strings or symbols. Got 'Integer'"]
    }.each do |label, (value, message)|
      [
        [{ "uniqueItems" => true }, [value, value.dup]],
        [{ "uniqueItems" => true }, [*0...16, value]],
        [{ "const" => [{ "a" => 2 }] }, [value]]
      ].each do |schema, instance|
        it "raises TypeError for #{label} compared by #{schema.inspect} in #{instance.length} items" do
          expect { JSONSchema.valid?(schema, instance) }.to raise_error(TypeError, message)
        end
      end
    end

    {
      "arrays" => ->(inner) { [inner] },
      "hashes" => ->(inner) { { "a" => inner } }
    }.each do |label, wrap|
      it "accepts #{label} nested up to the depth limit and raises past it" do
        nest = ->(levels) { levels.times.reduce(1) { |inner, _| wrap.call(inner) } }
        {
          { "type" => "string" } => ->(levels) { nest.call(levels) },
          { "uniqueItems" => true } => ->(levels) { [nest.call(levels - 1), nest.call(levels - 1)] },
          { "uniqueItems" => true, "minItems" => 1 } => ->(levels) { [*2..17, nest.call(levels - 1)] }
        }.each do |schema, build|
          expect(JSONSchema.each_error(schema, build.call(255))).to be_an(Array)
        end
        expect { JSONSchema.each_error({ "type" => "string" }, nest.call(256)) }
          .to raise_error(ArgumentError, "Exceeded maximum nesting depth (255)")
      end
    end

    [
      "ab".encode("UTF-16LE"),
      "\u00C3\u00A9".encode("ISO-8859-1")
    ].each do |value|
      it "raises EncodingError for text in #{value.encoding}" do
        [
          -> { JSONSchema.valid?({ "maxLength" => 1 }, value) },
          -> { JSONSchema.valid?({ "propertyNames" => { "maxLength" => 1 } }, { value => 1 }) },
          -> { JSONSchema.valid?({ "const" => value }, 1) },
          -> { JSONSchema::Canonical::JSON.to_string(value) },
          -> { JSONSchema.validator_cls_for(value) }
        ].each { |read| expect(&read).to raise_error(EncodingError, "String is not valid UTF-8") }
      end
    end

    # A value that contains itself twice would take 2^255 visits; the second member here only counts
    # them, as every read of a `BigDecimal` calls `to_s`.
    {
      "an array" => ->(member) { [].tap { |array| array.push(array, member) } },
      "a hash" => ->(member) { {}.tap { |hash| hash.merge!("a" => hash, "b" => member) } }
    }.each do |label, build|
      {
        "in an error" => [{ "type" => "string" }, ->(value) { value }],
        "hashed" => [{ "uniqueItems" => true }, ->(value) { [*0...16, value] }]
      }.each do |place, (schema, wrap)|
        {
          "validate!" => ->(instance) { JSONSchema.validate!(schema, instance) },
          "each_error" => ->(instance) { JSONSchema.each_error(schema, instance).to_a },
          "evaluate" => ->(instance) { JSONSchema.evaluate(schema, instance).list }
        }.each do |method, check|
          it "reads no member of #{label} #{place} past the depth limit in #{method}" do
            instance = wrap.call(build.call(BigDecimal("1.5")))
            reads = 0
            trace = TracePoint.new(:c_call) { |call| reads += 1 if call.defined_class == BigDecimal }
            trace.enable do
              expect { check.call(instance) }.to raise_error(ArgumentError, "Exceeded maximum nesting depth (255)")
            end
            expect(reads).to eq(0)
          end
        end
      end
    end
  end

  # Without kept results, each definition doubles the time.
  {
    "a hash" => [->(refs) { { "properties" => { "a" => refs[0], "b" => refs[1] } } },
                 {}.tap { |hash| hash.merge!("a" => hash, "b" => hash) }],
    "an array" => [->(refs) { { "prefixItems" => refs } }, [].tap { |array| array.push(array, array) }]
  }.each do |label, (definition, instance)|
    it "validates #{label} that contains itself against many definitions" do
      count = 64
      definitions = (0...count).to_h do |index|
        [index.to_s, definition.call([1, 2].map { |step| { "$ref" => "#/$defs/#{(index + step) % count}" } })]
      end
      schema = { "$ref" => "#/$defs/0", "$defs" => definitions }
      expect(JSONSchema.valid?(schema, instance)).to be(true)
    end
  end

  describe "#==" do
    it "returns true for errors with same message, schema_path, and instance_path" do
      schema = { "type" => "string" }
      e1 = JSONSchema.each_error(schema, 42).first
      e2 = JSONSchema.each_error(schema, 42).first
      expect(e1).to eq(e2)
    end

    it "returns false for errors with different schema paths" do
      e1 = JSONSchema.each_error({ "type" => "string" }, 42).first
      e2 = JSONSchema.each_error({ "type" => "integer" }, "hello").first
      expect(e1).not_to eq(e2)
    end

    it "returns false when compared to non-ValidationError" do
      error = JSONSchema.each_error({ "type" => "string" }, 42).first
      expect(error).not_to eq("not an error")
    end
  end

  describe "#hash" do
    it "returns same hash for equal errors" do
      schema = { "type" => "string" }
      e1 = JSONSchema.each_error(schema, 42).first
      e2 = JSONSchema.each_error(schema, 42).first
      expect(e1.hash).to eq(e2.hash)
    end

    it "works with Array#uniq" do
      schema = { "type" => "string" }
      e1 = JSONSchema.each_error(schema, 42).first
      e2 = JSONSchema.each_error(schema, 42).first
      expect([e1, e2].uniq.size).to eq(1)
    end

    it "works as Hash keys" do
      schema = { "type" => "string" }
      e1 = JSONSchema.each_error(schema, 42).first
      e2 = JSONSchema.each_error(schema, 42).first
      h = { e1 => "first" }
      expect(h[e2]).to eq("first")
    end
  end

  describe "#instance_path_pointer" do
    it "converts instance path to JSON Pointer" do
      schema = {
        "type" => "object",
        "properties" => {
          "users" => {
            "type" => "array",
            "items" => { "type" => "string" }
          }
        }
      }
      begin
        JSONSchema.validate!(schema, { "users" => [123] })
        raise "Expected ValidationError"
      rescue JSONSchema::ValidationError => e
        expect(e.instance_path).to eq(["users", 0])
        expect(e.instance_path_pointer).to eq("/users/0")
      end
    end
  end

  describe "#schema_path_pointer" do
    it "converts schema path to JSON Pointer" do
      schema = { "type" => "string" }
      begin
        JSONSchema.validate!(schema, 42)
        raise "Expected ValidationError"
      rescue JSONSchema::ValidationError => e
        expect(e.schema_path_pointer).to eq("/type")
      end
    end
  end
end

RSpec.describe JSONSchema::Evaluation do
  let(:schema) { { "type" => "string" } }

  describe "#valid?" do
    it "returns true for valid instance" do
      eval = JSONSchema.evaluate(schema, "hello")
      expect(eval.valid?).to be true
    end

    it "returns false for invalid instance" do
      eval = JSONSchema.evaluate(schema, 42)
      expect(eval.valid?).to be false
    end
  end

  describe "#flag" do
    it "returns flag output format" do
      eval = JSONSchema.evaluate(schema, "hello")
      flag = eval.flag
      expect(flag).to be_a(Hash)
      expect(flag[:valid]).to be true
    end

    it "returns only valid key" do
      eval = JSONSchema.evaluate(schema, "hello")
      expect(eval.flag.keys).to eq([:valid])
    end
  end

  describe "#list" do
    it "returns list output format for valid instance" do
      eval = JSONSchema.evaluate(schema, "hello")
      list = eval.list
      expect(list).to be_a(Hash)
      expect(list[:valid]).to be true
    end

    it "contains details for evaluation" do
      eval = JSONSchema.evaluate(schema, 42)
      list = eval.list
      expect(list[:valid]).to be false
      expect(list[:details]).to be_an(Array)
    end
  end

  describe "#hierarchical" do
    it "returns hierarchical output format" do
      eval = JSONSchema.evaluate(schema, "hello")
      hier = eval.hierarchical
      expect(hier).to be_a(Hash)
      expect(hier[:valid]).to be true
    end

    it "contains nested structure" do
      schema = { "type" => "object", "properties" => { "name" => { "type" => "string" } } }
      eval = JSONSchema.evaluate(schema, { "name" => "Alice" })
      hier = eval.hierarchical
      expect(hier[:valid]).to be true
    end
  end

  describe "#annotations" do
    it "returns array of annotations" do
      schema = { "type" => "object", "title" => "Test" }
      eval = JSONSchema.evaluate(schema, {})
      expect(eval.annotations).to be_an(Array)
    end
  end

  describe "#errors" do
    it "returns empty array for valid instance" do
      eval_result = JSONSchema.evaluate(schema, "hello")
      expect(eval_result.errors).to eq([])
    end

    it "returns array of errors for invalid instance" do
      eval_result = JSONSchema.evaluate(schema, 42)
      expect(eval_result.errors.size).to eq(1)
      error = eval_result.errors.first
      expect(error).to have_key(:instanceLocation)
      expect(error).to have_key(:schemaLocation)
      expect(error).to have_key(:error)
    end
  end

  describe "#inspect" do
    it "returns readable representation" do
      eval_result = JSONSchema.evaluate(schema, "hello")
      expect(eval_result.inspect).to eq("#<JSONSchema::Evaluation valid=true>")
    end
  end
end

RSpec.describe JSONSchema::Meta do
  describe ".valid?" do
    it "returns true for valid schema" do
      schema = { "type" => "string" }
      expect(JSONSchema::Meta.valid?(schema)).to be true
    end

    it "returns false for invalid schema" do
      schema = { "type" => "invalid_type" }
      expect(JSONSchema::Meta.valid?(schema)).to be false
    end

    it "accepts optional registry keyword argument" do
      registry = JSONSchema::Registry.new([
                                            ["https://example.com/ref.json", { "type" => "string" }]
                                          ])
      schema = { "$ref" => "https://example.com/ref.json" }
      expect(JSONSchema::Meta.valid?(schema, registry: registry)).to be true
    end

    it "rejects a Draft 2019-09 schema with a nested illegal type" do
      schema = { "$schema" => "https://json-schema.org/draft/2019-09/schema",
                 "anyOf" => [{ "type" => "string" }, { "type" => 1 }] }
      expect(JSONSchema::Meta.valid?(schema)).to be false
    end

    it "accepts a Draft 2019-09 schema with valid nested types" do
      schema = { "$schema" => "https://json-schema.org/draft/2019-09/schema",
                 "anyOf" => [{ "type" => "string" }, { "type" => "integer" }] }
      expect(JSONSchema::Meta.valid?(schema)).to be true
    end
  end

  describe "with a subschema of another draft" do
    let(:draft4) { "http://json-schema.org/draft-04/schema#" }
    let(:valid) do
      { "$schema" => "http://json-schema.org/draft-07/schema#",
        "definitions" => { "a" => { "$schema" => draft4, "minimum" => 0, "exclusiveMinimum" => true } } }
    end
    let(:invalid) { { "$defs" => { "a" => { "$schema" => draft4, "exclusiveMinimum" => 5 } } } }
    let(:registry) { JSONSchema::Registry.new([["https://example.com/other", {}]]) }

    it "accepts one its own meta-schema accepts" do
      [valid, JSON.generate(valid)].each do |schema|
        expect(JSONSchema::Meta.valid?(schema)).to be true
        expect(JSONSchema::Meta.validate!(schema)).to be_nil
        expect(JSONSchema::Meta.valid?(schema, registry: registry)).to be true
        expect(JSONSchema::Meta.validate!(schema, registry: registry)).to be_nil
      end
    end

    it "rejects one its own meta-schema rejects" do
      [invalid, JSON.generate(invalid)].each do |schema|
        [{}, { registry: registry }].each do |options|
          expect(JSONSchema::Meta.valid?(schema, **options)).to be false
          expect { JSONSchema::Meta.validate!(schema, **options) }
            .to raise_error(JSONSchema::ValidationError, '5 is not of type "boolean"') { |error|
              expect(error.instance_path).to eq(["$defs", "a", "exclusiveMinimum"])
            }
        end
      end
    end

    it "raises TypeError for a value in it that has no JSON form" do
      schema = { "$defs" => { "a" => { "$schema" => draft4, "x-vendor" => Object.new } } }
      expect { JSONSchema::Meta.valid?(schema) }.to raise_error(TypeError, "Unsupported type: 'Object'")
      expect { JSONSchema::Meta.validate!(schema) }.to raise_error(TypeError, "Unsupported type: 'Object'")
    end
  end

  [
    ["http://json-schema.org/draft-04/schema#", 1, '1 is not of type "boolean"'],
    ["http://json-schema.org/draft-06/schema#", true, 'true is not of type "number"'],
    ["https://json-schema.org/draft/2019-09/schema", true, 'true is not of type "number"']
  ].each do |draft, exclusive_minimum, message|
    it "checks a schema against the meta-schema of #{draft}" do
      schema = { "$schema" => draft, "minimum" => 0 }
      expect(JSONSchema::Meta.valid?(schema)).to be true
      expect(JSONSchema::Meta.validate!(schema)).to be_nil
      schema["exclusiveMinimum"] = exclusive_minimum
      expect(JSONSchema::Meta.valid?(schema)).to be false
      expect { JSONSchema::Meta.validate!(schema) }
        .to raise_error(JSONSchema::ValidationError, message) { |error|
          expect(error.instance_path).to eq(["exclusiveMinimum"])
        }
    end
  end

  it "rejects a schema that contains itself" do
    schema = { "type" => "unknown" }
    schema["properties"] = { "a" => schema }
    expect(JSONSchema::Meta.valid?(schema)).to be false
  end

  # The schema is read in place, so a value the meta-schema never looks at needs no JSON form.
  describe "reading the schema in place" do
    let(:schema) { { "type" => "string", "x-vendor" => Object.new } }

    it "checks it with valid?" do
      expect(JSONSchema::Meta.valid?(schema)).to be true
    end

    it "checks it with validate!" do
      expect(JSONSchema::Meta.validate!(schema)).to be_nil
    end
  end

  describe "with a meta-schema outside the bundled ones" do
    it "checks the schema against the document $schema names" do
      Tempfile.create(["meta", ".json"]) do |file|
        file.write(JSON.generate({ "$schema" => "https://json-schema.org/draft/2020-12/schema", "required" => ["x"] }))
        file.close
        uri = "file:///#{file.path.delete_prefix('/')}"
        expect(JSONSchema::Meta.valid?({ "$schema" => uri, "x" => 1 })).to be true
        expect(JSONSchema::Meta.valid?({ "$schema" => uri })).to be false
        expect(JSONSchema::Meta.validate!({ "$schema" => uri, "x" => 1 })).to be_nil
        expect { JSONSchema::Meta.validate!({ "$schema" => uri }) }
          .to raise_error(JSONSchema::ValidationError, '"x" is a required property')
      end
    end

    it "raises ReferencingError when it cannot be retrieved" do
      schema = { "$schema" => "urn:example:missing" }
      message = "Resource 'urn:example:missing' is not present in a registry and retrieving it failed: Unknown scheme urn"
      expect { JSONSchema::Meta.valid?(schema) }.to raise_error(JSONSchema::ReferencingError, message)
      expect { JSONSchema::Meta.validate!(schema) }.to raise_error(JSONSchema::ReferencingError, message)
    end
  end

  %w[
    http://json-schema.org/draft-04/schema#
    http://json-schema.org/draft-06/schema#
    http://json-schema.org/draft-07/schema#
    https://json-schema.org/draft/2019-09/schema
    https://json-schema.org/draft/2020-12/schema
  ].each do |draft|
    describe "with a #{draft} schema that contains itself" do
      it "accepts a valid one" do
        schema = { "$schema" => draft }
        schema["properties"] = { "a" => schema }
        expect(JSONSchema::Meta.valid?(schema)).to be true
        expect(JSONSchema::Meta.validate!(schema)).to be_nil
      end

      it "rejects an invalid one" do
        schema = { "$schema" => draft }
        schema["properties"] = { "a" => schema, "b" => { "minLength" => "1" } }
        expect(JSONSchema::Meta.valid?(schema)).to be false
        expect { JSONSchema::Meta.validate!(schema) }
          .to raise_error(JSONSchema::ValidationError, '"1" is not of type "integer"') { |error|
            expect(error.instance_path).to eq(%w[properties a properties b minLength])
          }
      end
    end
  end

  describe ".validate!" do
    it "returns nil for valid schema" do
      schema = { "type" => "string" }
      expect(JSONSchema::Meta.validate!(schema)).to be_nil
    end

    it "raises ValidationError for invalid schema" do
      schema = { "type" => "invalid_type" }
      expect { JSONSchema::Meta.validate!(schema) }.to raise_error(JSONSchema::ValidationError)
    end

    context "with a registry" do
      let(:registry) { JSONSchema::Registry.new([["https://example.com/ref.json", { "type" => "string" }]]) }

      it "returns nil for a valid schema" do
        schema = { "$ref" => "https://example.com/ref.json" }
        expect(JSONSchema::Meta.validate!(schema, registry: registry)).to be_nil
      end

      it "raises ValidationError for an invalid schema" do
        expect { JSONSchema::Meta.validate!({ "type" => "invalid_type" }, registry: registry) }
          .to raise_error(JSONSchema::ValidationError) { |e| expect(e.instance_path).to eq(["type"]) }
      end

      it "raises ReferencingError for a meta-schema outside the registry" do
        schema = { "$schema" => "https://example.com/unknown" }
        message = "Resource 'https://example.com/unknown' is not present in a registry and retrieving it failed: " \
                  "Retrieving external resources is not supported once the registry is populated"
        expect { JSONSchema::Meta.validate!(schema, registry: registry) }
          .to raise_error(JSONSchema::ReferencingError, message)
        expect { JSONSchema::Meta.valid?(schema, registry: registry) }
          .to raise_error(JSONSchema::ReferencingError, message)
      end

      it "validates against a meta-schema the registry holds" do
        registry = JSONSchema::Registry.new(
          [["https://example.com/meta", { "$schema" => "https://json-schema.org/draft/2020-12/schema", "type" => "object", "required" => ["x"] }]]
        )
        expect(JSONSchema::Meta.valid?({ "$schema" => "https://example.com/meta", "x" => 1 }, registry: registry))
          .to be true
        expect(JSONSchema::Meta.valid?({ "$schema" => "https://example.com/meta" }, registry: registry)).to be false
      end
    end
  end
end

RSpec.describe "Custom keywords" do
  let(:even_validator_class) do
    Class.new do
      def initialize(_parent_schema, value, _schema_path)
        @enabled = value
      end

      def validate(instance)
        return unless @enabled
        return unless instance.is_a?(Integer)

        raise "#{instance} is not even" if instance.odd?
      end
    end
  end

  let(:range_validator_class) do
    Class.new do
      def initialize(_parent_schema, value, _schema_path)
        @min = value["min"] || -Float::INFINITY
        @max = value["max"] || Float::INFINITY
      end

      def validate(instance)
        return unless instance.is_a?(Numeric)

        raise "Value #{instance} not in range [#{@min}, #{@max}]" unless (@min..@max).cover?(instance)
      end
    end
  end

  let(:all_positive_validator_class) do
    Class.new do
      def initialize(_parent_schema, _value, _schema_path); end

      def validate(instance)
        first_error = iter_errors(instance).first
        raise first_error if first_error
      end

      def iter_errors(instance)
        return [] unless instance.is_a?(Array)

        instance.each_index.select { |index| instance[index].negative? }
                .map { |index| ArgumentError.new("item #{index} is negative") }
      end
    end
  end

  BACKENDS.each do |backend_name, backend|
    context "with the #{backend_name} backend" do
      describe "with validator_for" do
        it "validates with custom even keyword" do
          validator = backend.validator_for(
            { "even" => true },
            keywords: { "even" => even_validator_class }
          )
          expect(validator.valid?(2)).to be true
          expect(validator.valid?(4)).to be true
          expect(validator.valid?(1)).to be false
          expect(validator.valid?(3)).to be false
          expect(validator.valid?("not a number")).to be true
        end

        it "can be disabled by setting value to false" do
          validator = backend.validator_for(
            { "even" => false },
            keywords: { "even" => even_validator_class }
          )
          expect(validator.valid?(1)).to be true
          expect(validator.valid?(3)).to be true
        end

        it "works with standard keywords" do
          validator = backend.validator_for(
            { "type" => "integer", "minimum" => 0, "even" => true },
            keywords: { "even" => even_validator_class }
          )
          expect(validator.valid?(2)).to be true
          expect(validator.valid?(100)).to be true
          expect(validator.valid?(3)).to be false
          expect(validator.valid?(-2)).to be false
          expect(validator.valid?("hello")).to be false
        end

        it "supports nested schemas" do
          validator = backend.validator_for(
            {
              "type" => "object",
              "properties" => {
                "count" => { "type" => "integer", "even" => true }
              }
            },
            keywords: { "even" => even_validator_class }
          )
          expect(validator.valid?({ "count" => 2 })).to be true
          expect(validator.valid?({ "count" => 3 })).to be false
        end

        it "supports range validator with object value" do
          validator = backend.validator_for(
            { "customRange" => { "min" => 0, "max" => 10 } },
            keywords: { "customRange" => range_validator_class }
          )
          expect(validator.valid?(5)).to be true
          expect(validator.valid?(0)).to be true
          expect(validator.valid?(10)).to be true
          expect(validator.valid?(-1)).to be false
          expect(validator.valid?(11)).to be false
        end
      end

      describe "with validate!" do
        it "raises on validation error" do
          validator = backend.validator_for(
            { "even" => true },
            keywords: { "even" => even_validator_class }
          )
          expect { validator.validate!(3) }.to raise_error(backend::ValidationError) do |error|
            expect(error.message).to include("3 is not even")
          end
        end
      end

      describe "with each_error" do
        it "returns errors for invalid instance" do
          validator = backend.validator_for(
            { "even" => true },
            keywords: { "even" => even_validator_class }
          )
          errors = validator.each_error(3).to_a
          expect(errors.size).to eq(1)
          expect(errors.first).to be_a(backend::ValidationError)
        end

        it "collects every error message from a keyword's iter_errors" do
          validator = backend.validator_for(
            { "all-positive" => true },
            keywords: { "all-positive" => all_positive_validator_class }
          )
          expect(validator.each_error([-1, 2, -3, -4]).map(&:message))
            .to eq(["item 0 is negative", "item 2 is negative", "item 3 is negative"])
        end
      end

      describe "with module-level functions" do
        it "works with valid?" do
          expect(backend.valid?({ "even" => true }, 2, keywords: { "even" => even_validator_class })).to be true
          expect(backend.valid?({ "even" => true }, 3, keywords: { "even" => even_validator_class })).to be false
        end

        it "works with validate!" do
          backend.validate!({ "even" => true }, 2, keywords: { "even" => even_validator_class })
          expect { backend.validate!({ "even" => true }, 3, keywords: { "even" => even_validator_class }) }
            .to raise_error(backend::ValidationError)
        end

        it "works with each_error" do
          errors = backend.each_error({ "even" => true }, 3, keywords: { "even" => even_validator_class }).to_a
          expect(errors.size).to eq(1)
        end
      end
    end
  end

  describe "with each_error" do
    it "collects every error from a keyword's iter_errors" do
      validator = JSONSchema.validator_for(
        { "all-positive" => true },
        keywords: { "all-positive" => all_positive_validator_class }
      )
      errors = validator.each_error([-1, 2, -3, -4]).to_a
      expect(errors.map { |error| error.cause.message })
        .to eq(["item 0 is negative", "item 2 is negative", "item 3 is negative"])
      expect(errors.map(&:cause)).to all(be_a(ArgumentError))
    end

    it "does not leak a keyword cause from evaluate into a later each_error" do
      validator = JSONSchema.validator_for(
        { "even" => true },
        keywords: { "even" => even_validator_class }
      )
      validator.evaluate(3)
      errors = validator.each_error(5).to_a
      expect(errors.first.cause.message).to eq("5 is not even")
    end

    it "keeps each error's cause aligned across multiple multi-error keywords" do
      pair_class = Class.new do
        def initialize(_parent_schema, value, _schema_path)
          @name = value
        end

        def validate(instance)
          first = iter_errors(instance).first
          raise first if first
        end

        def iter_errors(_instance)
          [ArgumentError.new("#{@name} 0"), ArgumentError.new("#{@name} 1")]
        end
      end
      validator = JSONSchema.validator_for(
        { "x" => "x", "y" => "y" },
        keywords: { "x" => pair_class, "y" => pair_class }
      )
      errors = validator.each_error(0).to_a
      expect(errors.map { |error| error.cause.message }).to eq(["x 0", "x 1", "y 0", "y 1"])
    end

    it "preserves an earlier keyword's cause across a reentrant keyword" do
      pusher = Class.new do
        def initialize(_parent_schema, _value, _schema_path); end

        def validate(instance)
          first = iter_errors(instance).first
          raise first if first
        end

        def iter_errors(_instance)
          [ArgumentError.new("a error")]
        end
      end
      reentrant = Class.new do
        def initialize(_parent_schema, _value, _schema_path); end

        def validate(instance)
          first = iter_errors(instance).first
          raise first if first
        end

        def iter_errors(_instance)
          # A nested top-level call while "a"'s cause is queued must not wipe it.
          JSONSchema.each_error({}, 1).to_a
          [ArgumentError.new("b error")]
        end
      end
      validator = JSONSchema.validator_for(
        { "a" => true, "b" => true },
        keywords: { "a" => pusher, "b" => reentrant }
      )
      errors = validator.each_error(0).to_a
      expect(errors.map { |error| error.cause&.message }).to eq(["a error", "b error"])
    end

    pair = Class.new do
      define_method(:initialize) { |_parent_schema, value, _schema_path| @name = value }
      def validate(instance) = raise(iter_errors(instance).first)
      def iter_errors(_instance) = [ArgumentError.new("#{@name} 0"), ArgumentError.new("#{@name} 1")]
    end

    %w[anyOf oneOf].each do |keyword|
      it "keeps each cause with its error after a failed #{keyword}" do
        schema = { "allOf" => [{ keyword => [{ "x" => "a" }, { "x" => "b" }] }, { "x" => "last" }] }
        errors = JSONSchema.each_error(schema, 0, keywords: { "x" => pair })
        expect(errors.map { |error| error.cause&.message }).to eq([nil, "last 0", "last 1"])
      end
    end

    it "keeps each cause with its error across unfinished enumerators" do
      enumerators = %w[a b].map do |name|
        JSONSchema.validator_for({ "x" => name }, keywords: { "x" => pair }).to_enum(:each_error, 0)
      end
      causes = Array.new(2) { enumerators.map { |enumerator| enumerator.next.cause&.message } }
      expect(causes).to eq([["a 0", "b 0"], ["a 1", "b 1"]])
    end
  end

  describe "with draft-specific validators" do
    it "works with all drafts" do
      [
        JSONSchema::Draft4Validator,
        JSONSchema::Draft6Validator,
        JSONSchema::Draft7Validator,
        JSONSchema::Draft201909Validator,
        JSONSchema::Draft202012Validator
      ].each do |validator_class|
        validator = validator_class.new({ "even" => true }, keywords: { "even" => even_validator_class })
        expect(validator.valid?(2)).to be true
        expect(validator.valid?(3)).to be false
      end
    end
  end

  describe "error handling" do
    it "raises error for non-class keyword validator" do
      expect { JSONSchema.validator_for({ "myKeyword" => true }, keywords: { "myKeyword" => "not a class" }) }
        .to raise_error(TypeError, /must be a class with 'new' and 'validate' methods/)
    end
  end

  describe "exception chaining" do
    let(:domain_error_class) do
      Class.new(StandardError) do
        attr_reader :field, :reason

        def initialize(field, reason)
          @field = field
          @reason = reason
          super("Field '#{field}': #{reason}")
        end
      end
    end

    it "sets cause to the original exception raised inside validate" do
      klass = Class.new do
        def initialize(_parent_schema, _value, _schema_path); end

        def validate(instance)
          raise "something went wrong for #{instance}"
        end
      end

      validator = JSONSchema.validator_for({ "kw" => true }, keywords: { "kw" => klass })
      expect { validator.validate!(42) }.to raise_error(JSONSchema::ValidationError) do |err|
        expect(err.cause).to be_a(RuntimeError)
        expect(err.cause.message).to eq("something went wrong for 42")
      end
    end

    it "preserves the exact user-defined exception class as cause" do
      domain_error = domain_error_class
      klass = Class.new do
        def initialize(_parent_schema, _value, _schema_path); end

        define_method(:validate) do |instance|
          raise domain_error.new("value", "must be positive") unless instance.is_a?(Integer) && instance.positive?
        end
      end

      validator = JSONSchema.validator_for({ "positive" => true }, keywords: { "positive" => klass })

      expect { validator.validate!(-1) }.to raise_error(JSONSchema::ValidationError) do |err|
        expect(err.cause).to be_a(domain_error)
        expect(err.cause.field).to eq("value")
        expect(err.cause.reason).to eq("must be positive")
        expect(err.message).to include("must be positive")
      end
    end

    it "sets cause on errors returned by each_error" do
      klass = Class.new do
        def initialize(_parent_schema, _value, _schema_path); end

        def validate(_instance)
          raise ArgumentError, "domain rule violated"
        end
      end

      validator = JSONSchema.validator_for({ "kw" => true }, keywords: { "kw" => klass })
      errors = validator.each_error(42).to_a
      expect(errors.size).to eq(1)
      expect(errors.first.cause).to be_a(ArgumentError)
      expect(errors.first.cause.message).to eq("domain rule violated")
    end
  end

  describe "lifetime management" do
    # A collected object is noticed only once another one takes its slot.
    def reclaim_garbage
      GC.start(full_mark: true, immediate_sweep: true)
      10_000.times { [Object.new, +"x"] }
    end

    it "does not leak keyword validator instances after validator disposal" do
      keyword_class = Class.new do
        def initialize(parent_schema, value, schema_path); end

        def validate(instance); end
      end

      LIFETIME_STRESS_ITERATIONS.times do
        JSONSchema.validator_for(
          { "customKeyword" => true },
          keywords: { "customKeyword" => keyword_class }
        )
      end

      LIFETIME_GC_ROUNDS.times do
        10_000.times { +"x" }
        GC.start(full_mark: true, immediate_sweep: true)
      end

      expect(ObjectSpace.each_object(keyword_class).count).to be <= 2
    end

    it "keeps keyword validator instances alive while wrapping reusable validators" do
      original_stress = GC.stress
      constructors = {
        "validator_for" => lambda do |schema, keywords|
          JSONSchema.validator_for(schema, keywords: keywords)
        end,
        "Draft7Validator.new" => lambda do |schema, keywords|
          JSONSchema::Draft7Validator.new(schema, keywords: keywords)
        end
      }
      GC.stress = true

      constructors.each do |label, constructor|
        LIFETIME_STRESS_ITERATIONS.times do |iteration|
          instance_ref = nil

          keyword_class = Class.new do
            define_method(:initialize) do |_parent_schema, _value, _schema_path|
              instance_ref = WeakRef.new(self)
            end

            def validate(instance); end
          end

          validator = constructor.call(
            { "customKeyword" => true },
            { "customKeyword" => keyword_class }
          )
          GC.start(full_mark: true, immediate_sweep: true)
          GC.compact if GC.respond_to?(:compact)

          expect(instance_ref).not_to be_nil
          expect(instance_ref.weakref_alive?).to be(
            true
          ), "#{label}: keyword instance was collected on iteration #{iteration}"
          expect(validator.valid?(1)).to be true
        end
      end
    ensure
      GC.stress = original_stress
    end

    it "keeps keyword validator instances alive through one-off validation calls" do
      schema = { "properties" => { "a" => { "customKeyword" => true }, "b" => { "customKeyword" => true } } }
      instance = { "a" => 1, "b" => 1 }
      calls = {
        "valid?" => ->(keywords) { JSONSchema.valid?(schema, instance, keywords: keywords) },
        "validate!" => ->(keywords) { JSONSchema.validate!(schema, instance, keywords: keywords) },
        "each_error" => ->(keywords) { JSONSchema.each_error(schema, instance, keywords: keywords).to_a },
        "evaluate" => ->(keywords) { JSONSchema.evaluate(schema, instance, keywords: keywords) }
      }

      calls.each do |label, call|
        refs = []
        alive = []
        keyword_class = Class.new do
          define_method(:initialize) do |_parent_schema, _value, _schema_path|
            refs << WeakRef.new(self)
          end

          define_method(:validate) do |_instance|
            GC.start(full_mark: true, immediate_sweep: true)
            GC.compact if GC.respond_to?(:compact)
            alive << refs.all?(&:weakref_alive?)
          end
        end

        call.call({ "customKeyword" => keyword_class })

        expect(alive.uniq).to eq([true]), "#{label}: a keyword instance was collected during the call"
      end
    end

    it "keeps keyword validator classes alive until custom keywords are compiled" do
      LIFETIME_STRESS_ITERATIONS.times do |iteration|
        observed_alive = nil

        keyword_class = Class.new do
          def initialize(parent_schema, value, schema_path); end

          def validate(instance); end
        end
        keyword_class_ref = WeakRef.new(keyword_class)

        keywords = { "customKeyword" => keyword_class }

        retriever = lambda do |_uri|
          keywords.clear
          GC.start(full_mark: true, immediate_sweep: true)
          GC.compact if GC.respond_to?(:compact)
          observed_alive = keyword_class_ref.weakref_alive?
          { "type" => "integer" }
        end

        schema = {
          "allOf" => [
            { "$ref" => "https://example.com/integer.json" },
            { "customKeyword" => true }
          ]
        }

        validator = JSONSchema.validator_for(schema, keywords: keywords, retriever: retriever)
        expect(validator.valid?(1)).to be true
        expect(observed_alive).to be(true), "keyword class was collected on iteration #{iteration}"
      end
    end

    {
      "JSONSchema" => lambda { |schema, keywords, &block|
        JSONSchema.each_error(schema, 1, keywords: keywords, &block)
      },
      "Validator" => lambda { |schema, keywords, &block|
        JSONSchema.validator_for(schema, keywords: keywords).each_error(1, &block)
      },
      "JsonTextValidator" => lambda { |schema, keywords, &block|
        JSONSchema::JsonTextValidator.new(schema, keywords: keywords).each_error("1", &block)
      }
    }.each do |target_name, each_error|
      it "keeps exceptions from validate alive until #{target_name}.each_error returns" do
        reclaim = method(:reclaim_garbage)
        keyword = Class.new do
          define_method(:initialize) { |_parent_schema, value, _schema_path| @value = value }
          define_method(:validate) do |_instance|
            reclaim.call
            raise ArgumentError, "error #{@value}"
          end
        end

        errors = each_error.call({ "a" => 1, "b" => 2, "c" => 3 }, { "a" => keyword, "b" => keyword, "c" => keyword })
        expect(errors.map { |error| [error.cause.class, error.cause.message] })
          .to eq([[ArgumentError, "error 1"], [ArgumentError, "error 2"], [ArgumentError, "error 3"]])
      end

      it "keeps exceptions from iter_errors alive while #{target_name}.each_error yields" do
        keyword = Class.new do
          def initialize(_parent_schema, _value, _schema_path); end

          def validate(_instance) = nil

          def iter_errors(_instance) = [ArgumentError.new("first"), "second", ArgumentError.new("third")]
        end

        causes = []
        each_error.call({ "k" => 1 }, { "k" => keyword }) do |error|
          reclaim_garbage
          causes << [error.cause.class, error.cause.message]
        end
        expect(causes).to eq([[ArgumentError, "first"], [RuntimeError, "second"], [ArgumentError, "third"]])
      end
    end

    it "keeps exceptions alive across a nested validation" do
      reclaim = method(:reclaim_garbage)
      raising = Class.new do
        define_method(:initialize) { |_parent_schema, value, _schema_path| @value = value }
        define_method(:validate) { |_instance| raise ArgumentError, "error #{@value}" }
      end
      validating = Class.new do
        def initialize(_parent_schema, _value, _schema_path); end

        define_method(:validate) do |_instance|
          JSONSchema.each_error({ "k" => 0 }, 1, keywords: { "k" => raising }) { |_error| reclaim.call }
        end
      end

      keywords = { "a" => raising, "b" => raising, "c" => raising, "nested" => validating }
      errors = JSONSchema.each_error({ "a" => 1, "b" => 2, "c" => 3, "nested" => true }, 1, keywords: keywords)
      expect(errors.map { |error| [error.cause.class, error.cause.message] })
        .to eq([[ArgumentError, "error 1"], [ArgumentError, "error 2"], [ArgumentError, "error 3"]])
    end

    it "exits normally after an abandoned enumerator" do
      script = <<~RUBY
        require "jsonschema_rs"
        keyword = Class.new do
          def initialize(*); end
          def validate(_instance) = nil
          def iter_errors(_instance) = [ArgumentError.new("first"), ArgumentError.new("second")]
        end
        validator = JSONSchema.validator_for({ "k" => 1 }, keywords: { "k" => keyword })
        print validator.enum_for(:each_error, 1).next.message
      RUBY
      output = IO.popen([RbConfig.ruby, *$LOAD_PATH.map { |path| "-I#{path}" }, "-e", script], &:read)
      expect([output, Process.last_status.exitstatus]).to eq(["first", 0])
    end

    it "keeps exceptions valid across GC.compact", compaction: true do
      keyword = Class.new do
        define_method(:initialize) { |_parent_schema, value, _schema_path| @value = value }
        define_method(:validate) do |_instance|
          GC.verify_compaction_references(expand_heap: false, toward: :empty)
          raise ArgumentError, "error #{@value}"
        end
      end

      schema = (1..4).to_h { |i| ["k#{i}", i] }
      errors = JSONSchema.each_error(schema, 1, keywords: schema.transform_values { keyword })
      expect(errors.map { |error| [error.cause.class, error.cause.message] })
        .to eq((1..4).map { |i| [ArgumentError, "error #{i}"] })
    end

    it "keeps direct retriever callbacks alive during keyword compilation" do
      LIFETIME_STRESS_ITERATIONS.times do |iteration|
        retriever_ref = nil
        observed_alive = nil

        keyword_class = Class.new do
          define_method(:initialize) do |_parent_schema, _value, _schema_path|
            GC.start(full_mark: true, immediate_sweep: true)
            GC.compact if GC.respond_to?(:compact)
            observed_alive = retriever_ref.weakref_alive?
          end

          def validate(instance); end
        end

        schema = {
          "allOf" => [
            { "customKeyword" => true },
            { "$ref" => "https://example.com/integer.json" }
          ]
        }

        validator = JSONSchema.validator_for(
          schema,
          keywords: { "customKeyword" => keyword_class },
          retriever: ->(_uri) { { "type" => "integer" } }.tap { |proc| retriever_ref = WeakRef.new(proc) }
        )
        expect(validator.valid?(1)).to be true
        expect(observed_alive).to be(true), "retriever proc was collected on iteration #{iteration}"
      end
    end
  end
end

RSpec.describe "Registry with validators" do
  it "keeps retriever callback alive while registry exists" do
    build_registry = lambda do
      retriever = lambda do |uri|
        { "type" => "string" } if uri == "https://example.com/string.json"
      end
      retriever_ref = WeakRef.new(retriever)
      [JSONSchema::Registry.new([], retriever: retriever), retriever_ref]
    end

    _registry, retriever_ref = build_registry.call

    LIFETIME_GC_ROUNDS.times do
      break unless retriever_ref.weakref_alive?

      10_000.times { +"x" }
      GC.start(full_mark: true, immediate_sweep: true)
    end

    expect(retriever_ref.weakref_alive?).to be true
  end

  it "validates with registry on module-level valid?" do
    registry = JSONSchema::Registry.new([
                                          ["https://example.com/string.json", { "type" => "string" }]
                                        ])
    schema = { "$ref" => "https://example.com/string.json" }
    expect(JSONSchema.valid?(schema, "hello", registry: registry)).to be true
    expect(JSONSchema.valid?(schema, 42, registry: registry)).to be false
  end

  it "validates with registry on module-level validate!" do
    registry = JSONSchema::Registry.new([
                                          ["https://example.com/string.json", { "type" => "string" }]
                                        ])
    schema = { "$ref" => "https://example.com/string.json" }
    expect(JSONSchema.validate!(schema, "hello", registry: registry)).to be_nil
    expect { JSONSchema.validate!(schema, 42, registry: registry) }.to raise_error(JSONSchema::ValidationError)
  end

  it "validates with registry on module-level each_error" do
    registry = JSONSchema::Registry.new([
                                          ["https://example.com/string.json", { "type" => "string" }]
                                        ])
    schema = { "$ref" => "https://example.com/string.json" }
    errors = JSONSchema.each_error(schema, 42, registry: registry).to_a
    expect(errors).not_to be_empty
    expect(errors.first).to be_a(JSONSchema::ValidationError)
  end

  it "validates with registry on module-level evaluate" do
    registry = JSONSchema::Registry.new([
                                          ["https://example.com/string.json", { "type" => "string" }]
                                        ])
    schema = { "$ref" => "https://example.com/string.json" }
    eval_result = JSONSchema.evaluate(schema, 42, registry: registry)
    expect(eval_result.valid?).to be false
  end

  it "validates with registry on validator_for" do
    registry = JSONSchema::Registry.new([
                                          ["https://example.com/string.json", { "type" => "string" }]
                                        ])
    schema = { "$ref" => "https://example.com/string.json" }
    validator = JSONSchema.validator_for(schema, registry: registry)
    expect(validator.valid?("hello")).to be true
    expect(validator.valid?(42)).to be false
  end

  it "uses registry retriever during validator compilation when only registry is provided" do
    registry = JSONSchema::Registry.new(
      [],
      retriever: lambda do |uri|
        { "type" => "string" } if uri == "https://example.com/string.json"
      end
    )
    validator = JSONSchema.validator_for({ "$ref" => "https://example.com/string.json" }, registry: registry)
    expect(validator.valid?("hello")).to be true
    expect(validator.valid?(42)).to be false
  end

  it "validates with registry on draft-specific validators" do
    registry = JSONSchema::Registry.new([
                                          ["https://example.com/string.json", { "type" => "string" }]
                                        ])
    schema = { "$ref" => "https://example.com/string.json" }
    [
      JSONSchema::Draft4Validator,
      JSONSchema::Draft6Validator,
      JSONSchema::Draft7Validator,
      JSONSchema::Draft201909Validator,
      JSONSchema::Draft202012Validator
    ].each do |klass|
      validator = klass.new(schema, registry: registry)
      expect(validator.valid?("hello")).to be true
      expect(validator.valid?(42)).to be false
    end
  end
end

RSpec.describe "validate_formats option" do
  it "does not validate formats by default" do
    schema = { "type" => "string", "format" => "email" }
    expect(JSONSchema.valid?(schema, "not-an-email")).to be true
  end

  it "validates formats when enabled" do
    schema = { "type" => "string", "format" => "email" }
    expect(JSONSchema.valid?(schema, "not-an-email", validate_formats: true)).to be false
    expect(JSONSchema.valid?(schema, "user@example.com", validate_formats: true)).to be true
  end

  it "explicitly disables format validation" do
    schema = { "type" => "string", "format" => "email" }
    expect(JSONSchema.valid?(schema, "not-an-email", validate_formats: false)).to be true
  end

  it "builds a Draft 7 schema with a pattern that nothing applies when disabled" do
    schema = { "definitions" => { "x" => { "pattern" => "[" } } }
    expect(JSONSchema::Draft7Validator.new(schema, validate_formats: false).valid?(1)).to be true
    expect { JSONSchema::Draft7Validator.new(schema) }
      .to raise_error(ArgumentError, '"[" is not a "regex"')
  end
end

RSpec.describe "ignore_unknown_formats option" do
  it "ignores unknown formats by default" do
    schema = { "type" => "string", "format" => "totally-made-up" }
    expect(JSONSchema.valid?(schema, "anything", validate_formats: true)).to be true
  end

  it "raises on unknown formats when not ignored" do
    schema = { "type" => "string", "format" => "totally-made-up" }
    expect do
      JSONSchema.valid?(schema, "anything", validate_formats: true, ignore_unknown_formats: false)
    end.to raise_error(ArgumentError, /Unknown format/)
  end
end

RSpec.describe JSONSchema::ValidationErrorKind do
  it "has name and value for single type error" do
    JSONSchema.validate!({ "type" => "string" }, 42)
    raise "Expected ValidationError"
  rescue JSONSchema::ValidationError => e
    expect(e.kind.name).to eq("type")
    expect(e.kind.value).to be_a(Hash)
    expect(e.kind.value[:types]).to eq(["string"])
  end

  it "has name and value for multiple type error" do
    JSONSchema.validate!({ "type" => %w[string number] }, [])
    raise "Expected ValidationError"
  rescue JSONSchema::ValidationError => e
    expect(e.kind.name).to eq("type")
    expect(e.kind.value[:types]).to eq(%w[number string])
  end

  it "keeps every expected type under GC stress" do
    types = %w[boolean string array object]
    validator = JSONSchema.validator_for({ "type" => types })
    original_stress = GC.stress
    GC.stress = true
    errors = validator.each_error(1)
    GC.stress = original_stress
    expect(errors.map { |error| error.kind.value[:types] }).to eq([types])
  ensure
    GC.stress = original_stress
  end

  it "has name and value for required error" do
    JSONSchema.validate!({ "type" => "object", "required" => ["name"] }, {})
    raise "Expected ValidationError"
  rescue JSONSchema::ValidationError => e
    expect(e.kind.name).to eq("required")
    expect(e.kind.value).to be_a(Hash)
    expect(e.kind.value).to have_key(:property)
    expect(e.kind.value[:property]).to eq("name")
  end

  it "returns a hash from to_h" do
    JSONSchema.validate!({ "type" => "string" }, 42)
    raise "Expected ValidationError"
  rescue JSONSchema::ValidationError => e
    h = e.kind.to_h
    expect(h).to be_a(Hash)
    expect(h[:name]).to eq("type")
    expect(h[:value]).to be_a(Hash)
  end

  it "has inspect and to_s" do
    JSONSchema.validate!({ "type" => "string" }, 42)
    raise "Expected ValidationError"
  rescue JSONSchema::ValidationError => e
    expect(e.kind.inspect).to eq('#<JSONSchema::ValidationErrorKind name="type">')
    expect(e.kind.to_s).to eq("type")
  end

  it "preserves anyOf context with sub-error details" do
    schema = { "anyOf" => [{ "type" => "string" }, { "type" => "integer" }] }
    errors = JSONSchema.each_error(schema, []).to_a
    expect(errors).not_to be_empty
    error = errors.first
    expect(error.kind.name).to eq("anyOf")
    context = error.kind.value[:context]
    expect(context).to be_an(Array)
    expect(context).not_to be_empty
    # Each branch has sub-errors with detailed fields
    sub_error = context.first.first
    expect(sub_error).to have_key(:message)
    expect(sub_error).to have_key(:instance_path)
    expect(sub_error).to have_key(:schema_path)
    expect(sub_error).to have_key(:evaluation_path)
    expect(sub_error).to have_key(:kind)
    expect(sub_error[:kind]).to eq("type")
  end

  it "masks anyOf context messages when mask option is used" do
    schema = { "anyOf" => [{ "type" => "string" }, { "type" => "integer" }] }
    validator = JSONSchema.validator_for(schema, mask: "[HIDDEN]")
    expect { validator.validate!(true) }.to raise_error(JSONSchema::ValidationError) do |error|
      context = error.kind.value[:context]
      messages = context.flatten.map { |entry| entry[:message] }
      expect(messages).to all(include("[HIDDEN]"))
      expect(messages.join(" ")).not_to include("true")
    end
  end

  it "preserves oneOf context with sub-error details" do
    schema = { "oneOf" => [{ "type" => "string" }, { "type" => "integer" }] }
    errors = JSONSchema.each_error(schema, []).to_a
    expect(errors).not_to be_empty
    error = errors.first
    expect(error.kind.name).to eq("oneOf")
    context = error.kind.value[:context]
    expect(context).to be_an(Array)
    sub_error = context.first.first
    expect(sub_error).to have_key(:evaluation_path)
    expect(sub_error).to have_key(:kind)
  end

  it "has name falseSchema for false schema error" do
    schema = false
    errors = JSONSchema.each_error(schema, "anything").to_a
    expect(errors).not_to be_empty
    expect(errors.first.kind.name).to eq("falseSchema")
  end

  it "has name and value for enum error" do
    schema = { "enum" => [1, 2, 3] }
    errors = JSONSchema.each_error(schema, 4).to_a
    expect(errors).not_to be_empty
    error = errors.first
    expect(error.kind.name).to eq("enum")
    expect(error.kind.value).to have_key(:options)
  end

  it "has name and value for minimum error" do
    schema = { "type" => "number", "minimum" => 10 }
    errors = JSONSchema.each_error(schema, 5).to_a
    expect(errors).not_to be_empty
    expect(errors.first.kind.name).to eq("minimum")
    expect(errors.first.kind.value).to have_key(:limit)
  end

  [
    ["minContains", { "contains" => { "const" => 1 }, "minContains" => 2 }, [1], 2],
    ["maxContains", { "contains" => { "const" => 1 }, "maxContains" => 1 }, [1, 1], 1]
  ].each do |name, schema, instance, limit|
    it "has name and value for #{name} error" do
      errors = JSONSchema.each_error(schema, instance).to_a
      expect(errors.first.kind.name).to eq(name)
      expect(errors.first.kind.value).to eq({ limit: limit })
    end
  end

  it "has name and value for maxLength error" do
    schema = { "type" => "string", "maxLength" => 3 }
    errors = JSONSchema.each_error(schema, "toolong").to_a
    expect(errors).not_to be_empty
    expect(errors.first.kind.name).to eq("maxLength")
    expect(errors.first.kind.value[:limit]).to eq(3)
  end

  it "has name and value for pattern error" do
    schema = { "type" => "string", "pattern" => "^a" }
    errors = JSONSchema.each_error(schema, "bbb").to_a
    expect(errors).not_to be_empty
    expect(errors.first.kind.name).to eq("pattern")
    expect(errors.first.kind.value).to have_key(:pattern)
  end

  it "has name and value for const error" do
    schema = { "const" => "hello" }
    errors = JSONSchema.each_error(schema, "world").to_a
    expect(errors).not_to be_empty
    expect(errors.first.kind.name).to eq("const")
    expect(errors.first.kind.value).to have_key(:expected_value)
  end

  it "has name uniqueItems for uniqueItems error" do
    schema = { "type" => "array", "uniqueItems" => true }
    errors = JSONSchema.each_error(schema, [1, 1]).to_a
    expect(errors).not_to be_empty
    expect(errors.first.kind.name).to eq("uniqueItems")
  end
end

RSpec.describe "Thread safety" do
  it "validates concurrently with shared validator" do
    schema = { "type" => "object", "properties" => { "name" => { "type" => "string" } }, "required" => ["name"] }
    validator = JSONSchema.validator_for(schema)

    threads = 10.times.map do |i|
      Thread.new do
        100.times do
          if i.even?
            expect(validator.valid?({ "name" => "Alice" })).to be true
          else
            expect(validator.valid?({})).to be false
          end
        end
      end
    end
    threads.each(&:join)
  end
end

RSpec.describe JSONSchema::ValidationError do
  describe "#verbose_message" do
    it "returns full context with schema path and instance" do
      schema = { "type" => "string" }
      begin
        JSONSchema.validate!(schema, 42)
        raise "Expected ValidationError"
      rescue JSONSchema::ValidationError => e
        expect(e.verbose_message).to eq(
          "42 is not of type \"string\"\n\nFailed validating \"type\" in schema\n\nOn instance:\n    42"
        )
      end
    end

    it "includes nested path for nested errors" do
      schema = {
        "type" => "object",
        "properties" => {
          "name" => { "type" => "string" }
        }
      }
      begin
        JSONSchema.validate!(schema, { "name" => 123 })
        raise "Expected ValidationError"
      rescue JSONSchema::ValidationError => e
        expect(e.verbose_message).to eq(
          "123 is not of type \"string\"\n\nFailed validating \"type\" in schema[\"properties\"][\"name\"]\n\nOn instance[\"name\"]:\n    123"
        )
      end
    end

    it "preserves numeric string keys as object properties in paths" do
      schema = {
        "type" => "object",
        "properties" => {
          "123" => { "type" => "string" }
        }
      }
      begin
        JSONSchema.validate!(schema, { "123" => 42 })
        raise "Expected ValidationError"
      rescue JSONSchema::ValidationError => e
        expect(e.verbose_message).to eq(
          "42 is not of type \"string\"\n\nFailed validating \"type\" in schema[\"properties\"][\"123\"]\n\nOn instance[\"123\"]:\n    42"
        )
      end
    end

    it "unescapes JSON Pointer segments in verbose paths" do
      schema = {
        "type" => "object",
        "properties" => {
          "a/b~c" => {
            "type" => "object",
            "properties" => {
              "123" => { "type" => "string" }
            }
          }
        }
      }
      begin
        JSONSchema.validate!(schema, { "a/b~c" => { "123" => 42 } })
        raise "Expected ValidationError"
      rescue JSONSchema::ValidationError => e
        expect(e.verbose_message).to eq(
          "42 is not of type \"string\"\n\nFailed validating \"type\" in schema[\"properties\"][\"a/b~c\"][\"properties\"][\"123\"]\n\nOn instance[\"a/b~c\"][\"123\"]:\n    42"
        )
      end
    end

    it "masks instance value when mask option is used" do
      schema = { "type" => "string" }
      validator = JSONSchema.validator_for(schema, mask: "[HIDDEN]")
      begin
        validator.validate!(42)
        raise "Expected ValidationError"
      rescue JSONSchema::ValidationError => e
        expect(e.verbose_message).to eq(
          "[HIDDEN] is not of type \"string\"\n\nFailed validating \"type\" in schema\n\nOn instance:\n    [HIDDEN]"
        )
      end
    end
  end
end

RSpec.describe "base_uri option" do
  it "resolves $ref relative to base_uri" do
    schema = { "$ref" => "#/$defs/name", "$defs" => { "name" => { "type" => "string" } } }
    validator = JSONSchema.validator_for(schema, base_uri: "http://example.com/schema")
    expect(validator.valid?("hello")).to be true
    expect(validator.valid?(42)).to be false
  end

  it "works with module-level valid?" do
    schema = { "$ref" => "#/$defs/name", "$defs" => { "name" => { "type" => "string" } } }
    expect(JSONSchema.valid?(schema, "hello", base_uri: "http://example.com/schema")).to be true
  end
end

RSpec.describe "pattern syntax" do
  [JSONSchema::RegexOptions, JSONSchema::FancyRegexOptions].each do |options|
    describe options do
      it "defaults to ECMA 262" do
        expect(options.new.syntax).to eq(:ecma262)
      end

      it "translates ECMA 262 patterns" do
        validator = JSONSchema.validator_for({ "pattern" => "^\\d+$" }, pattern_options: options.new(syntax: :ecma262))
        expect(validator.valid?("٣")).to be false
      end

      it "passes patterns to the engine unchanged" do
        opts = options.new(syntax: :engine)
        expect(opts.syntax).to eq(:engine)
        expect(JSONSchema.validator_for({ "pattern" => "^\\d+$" }, pattern_options: opts).valid?("٣")).to be true
        schema = { "patternProperties" => { "^\\d+$" => {} }, "additionalProperties" => false }
        expect(JSONSchema.validator_for(schema, pattern_options: opts).valid?({ "٣" => 1 })).to be true
      end

      it "rejects an unknown syntax" do
        expect { options.new(syntax: :pcre) }
          .to raise_error(ArgumentError, "Unknown pattern syntax: :pcre. Expected :ecma262 or :engine")
      end
    end
  end
end

RSpec.describe JSONSchema::RegexOptions do
  it "creates options with defaults" do
    opts = JSONSchema::RegexOptions.new
    expect(opts.size_limit).to be_nil
    expect(opts.dfa_size_limit).to be_nil
  end

  it "creates options with custom values" do
    opts = JSONSchema::RegexOptions.new(size_limit: 1024, dfa_size_limit: 2048)
    expect(opts.size_limit).to eq(1024)
    expect(opts.dfa_size_limit).to eq(2048)
  end

  it "can be passed as pattern_options" do
    opts = JSONSchema::RegexOptions.new(size_limit: 10_000_000)
    schema = { "type" => "string", "pattern" => "^test$" }
    validator = JSONSchema.validator_for(schema, pattern_options: opts)
    expect(validator.valid?("test")).to be true
    expect(validator.valid?("other")).to be false
  end

  {
    { size_limit: 1024 } => "size_limit=1024, dfa_size_limit=nil",
    { dfa_size_limit: 2048 } => "size_limit=nil, dfa_size_limit=2048"
  }.each do |kwargs, rendered|
    it "has inspect output for #{kwargs}" do
      opts = JSONSchema::RegexOptions.new(**kwargs)
      expect(opts.inspect).to eq("#<JSONSchema::RegexOptions #{rendered}, syntax=:ecma262>")
    end
  end
end

RSpec.describe JSONSchema::FancyRegexOptions do
  it "creates options with defaults" do
    opts = JSONSchema::FancyRegexOptions.new
    expect(opts.backtrack_limit).to be_nil
    expect(opts.size_limit).to be_nil
    expect(opts.dfa_size_limit).to be_nil
  end

  it "creates options with custom values" do
    opts = JSONSchema::FancyRegexOptions.new(backtrack_limit: 1000, size_limit: 2048)
    expect(opts.backtrack_limit).to eq(1000)
    expect(opts.size_limit).to eq(2048)
  end

  it "can be passed as pattern_options" do
    opts = JSONSchema::FancyRegexOptions.new(backtrack_limit: 1_000_000)
    schema = { "type" => "string", "pattern" => "^test$" }
    validator = JSONSchema.validator_for(schema, pattern_options: opts)
    expect(validator.valid?("test")).to be true
    expect(validator.valid?("other")).to be false
  end

  {
    { backtrack_limit: 1000 } => "backtrack_limit=1000, size_limit=nil, dfa_size_limit=nil",
    { size_limit: 5, dfa_size_limit: 6 } => "backtrack_limit=nil, size_limit=5, dfa_size_limit=6"
  }.each do |kwargs, rendered|
    it "has inspect output for #{kwargs}" do
      opts = JSONSchema::FancyRegexOptions.new(**kwargs)
      expect(opts.inspect).to eq("#<JSONSchema::FancyRegexOptions #{rendered}, syntax=:ecma262>")
    end
  end

  it "applies dfa_size_limit to the compiled pattern" do
    opts = JSONSchema::FancyRegexOptions.new(dfa_size_limit: 100_000)
    validator = JSONSchema.validator_for({ "pattern" => "^a+$" }, pattern_options: opts)
    expect(validator.valid?("aa")).to be true
    expect(validator.valid?("b")).to be false
  end
end

RSpec.describe JSONSchema::EmailOptions do
  it "creates options with defaults" do
    opts = JSONSchema::EmailOptions.new
    expect(opts.require_tld).to be false
    expect(opts.allow_domain_literal).to be true
    expect(opts.allow_display_text).to be true
    expect(opts.minimum_sub_domains).to be_nil
  end

  it "creates options with custom values" do
    opts = JSONSchema::EmailOptions.new(
      require_tld: false,
      allow_domain_literal: true,
      allow_display_text: true,
      minimum_sub_domains: 2
    )
    expect(opts.require_tld).to be false
    expect(opts.allow_domain_literal).to be true
    expect(opts.allow_display_text).to be true
    expect(opts.minimum_sub_domains).to eq(2)
  end

  it "can be passed as email_options" do
    opts = JSONSchema::EmailOptions.new(require_tld: false)
    schema = { "type" => "string", "format" => "email" }
    validator = JSONSchema.validator_for(schema, validate_formats: true, email_options: opts)
    expect(validator.valid?("user@localhost")).to be true
  end

  {
    { require_tld: true, minimum_sub_domains: 2 } =>
      "require_tld=true, allow_domain_literal=true, allow_display_text=true, minimum_sub_domains=2",
    { allow_domain_literal: false, allow_display_text: false } =>
      "require_tld=false, allow_domain_literal=false, allow_display_text=false, minimum_sub_domains=nil"
  }.each do |kwargs, rendered|
    it "has inspect output for #{kwargs}" do
      expect(JSONSchema::EmailOptions.new(**kwargs).inspect).to eq("#<JSONSchema::EmailOptions #{rendered}>")
    end
  end
end

RSpec.describe JSONSchema::HttpOptions do
  it "creates options with defaults" do
    opts = JSONSchema::HttpOptions.new
    expect(opts.timeout).to be_nil
    expect(opts.connect_timeout).to be_nil
    expect(opts.tls_verify).to be true
    expect(opts.ca_cert).to be_nil
  end

  it "creates options with custom values" do
    opts = JSONSchema::HttpOptions.new(timeout: 30.0, connect_timeout: 5.0, tls_verify: false)
    expect(opts.timeout).to eq(30.0)
    expect(opts.connect_timeout).to eq(5.0)
    expect(opts.tls_verify).to be false
  end

  {
    { timeout: 30.0, tls_verify: false } => "timeout=30, connect_timeout=nil, tls_verify=false, ca_cert=nil",
    { connect_timeout: 5.0, ca_cert: "/ca.pem" } =>
      'timeout=nil, connect_timeout=5, tls_verify=true, ca_cert="/ca.pem"'
  }.each do |kwargs, rendered|
    it "has inspect output for #{kwargs}" do
      expect(JSONSchema::HttpOptions.new(**kwargs).inspect).to eq("#<JSONSchema::HttpOptions #{rendered}>")
    end
  end

  it "builds a validator that skips TLS verification" do
    opts = JSONSchema::HttpOptions.new(tls_verify: false)
    expect(JSONSchema.validator_for({ "type" => "string" }, http_options: opts).valid?("a")).to be true
  end

  it "raises ArgumentError for a CA certificate that cannot be read" do
    opts = JSONSchema::HttpOptions.new(ca_cert: "/nonexistent.pem")
    expect { JSONSchema.validator_for({ "type" => "string" }, http_options: opts) }
      .to raise_error(ArgumentError, "Failed to read certificate file '/nonexistent.pem': No such file or directory (os error 2)")
  end

  it "raises ArgumentError for a CA certificate file without certificates" do
    Tempfile.create("ca.pem") do |file|
      opts = JSONSchema::HttpOptions.new(ca_cert: file.path)
      expect { JSONSchema.validator_for({ "type" => "string" }, http_options: opts) }
        .to raise_error(ArgumentError, "Failed to read certificate file '#{file.path}': no certificates found")
    end
  end

  it "raises ArgumentError for negative timeout" do
    schema = { "type" => "string" }
    opts = JSONSchema::HttpOptions.new(timeout: -1.0)
    expect { JSONSchema.validator_for(schema, http_options: opts) }
      .to raise_error(ArgumentError, /http_options\.timeout/)
  end

  it "raises ArgumentError for non-finite connect_timeout" do
    schema = { "type" => "string" }
    opts = JSONSchema::HttpOptions.new(connect_timeout: Float::NAN)
    expect { JSONSchema.validator_for(schema, http_options: opts) }
      .to raise_error(ArgumentError, /http_options\.connect_timeout/)
  end

  it "raises ArgumentError for oversized timeout" do
    schema = { "type" => "string" }
    opts = JSONSchema::HttpOptions.new(timeout: Float::MAX)
    expect { JSONSchema.validator_for(schema, http_options: opts) }
      .to raise_error(ArgumentError, /http_options\.timeout/)
  end
end

RSpec.describe "Evaluation output structure" do
  let(:schema) do
    {
      "type" => "object",
      "properties" => { "name" => { "type" => "string" }, "age" => { "type" => "integer" } },
      "required" => ["name"]
    }
  end

  describe "#list" do
    it "has valid and details keys" do
      eval = JSONSchema.evaluate(schema, { "name" => 42 })
      list = eval.list
      expect(list).to have_key(:valid)
      expect(list).to have_key(:details)
      expect(list[:valid]).to be false
      expect(list[:details]).to be_an(Array)
      expect(list[:details]).not_to be_empty
    end
  end

  describe "#hierarchical" do
    it "has valid key and nested details" do
      eval = JSONSchema.evaluate(schema, { "name" => "Alice", "age" => 30 })
      hier = eval.hierarchical
      expect(hier).to have_key(:valid)
      expect(hier[:valid]).to be true
    end

    it "has nested details for invalid instance" do
      eval = JSONSchema.evaluate(schema, { "name" => 42 })
      hier = eval.hierarchical
      expect(hier[:valid]).to be false
      expect(hier).to have_key(:details)
    end
  end

  describe "#errors" do
    it "has complete error structure" do
      eval = JSONSchema.evaluate(schema, {})
      errors = eval.errors
      expect(errors).not_to be_empty
      error = errors.first
      expect(error).to have_key(:instanceLocation)
      expect(error).to have_key(:schemaLocation)
      expect(error).to have_key(:error)
      expect(error).to have_key(:absoluteKeywordLocation)
    end
  end

  it "gives the absolute location of a keyword under $id" do
    evaluation = JSONSchema.evaluate({ "$id" => "https://example.com/s", "type" => "string" }, 1)
    expect(evaluation.errors).to eq(
      [
        {
          schemaLocation: "https://example.com/s#/type", absoluteKeywordLocation: "https://example.com/s#/type",
          instanceLocation: "", error: '1 is not of type "string"'
        }
      ]
    )
  end

  describe "#annotations" do
    it "has complete annotation structure" do
      eval = JSONSchema.evaluate(schema, { "name" => "Alice" })
      annotations = eval.annotations
      expect(annotations).to be_an(Array)
      next if annotations.empty?

      annotation = annotations.first
      expect(annotation).to have_key(:instanceLocation)
      expect(annotation).to have_key(:schemaLocation)
      expect(annotation).to have_key(:annotations)
    end
  end
end

RSpec.describe "evaluation_path_pointer" do
  it "returns evaluation path as JSON Pointer" do
    schema = {
      "type" => "object",
      "properties" => {
        "name" => { "type" => "string" }
      }
    }
    begin
      JSONSchema.validate!(schema, { "name" => 123 })
      raise "Expected ValidationError"
    rescue JSONSchema::ValidationError => e
      expect(e.evaluation_path_pointer).to be_a(String)
    end
  end
end

RSpec.describe "BigDecimal and large numbers" do
  BACKENDS.each do |backend_name, backend|
    context "with the #{backend_name} backend" do
      it "validates large integers" do
        schema = { "type" => "integer", "minimum" => 0 }
        expect(backend.valid?(schema, 10**100)).to be true
        expect(backend.valid?(schema, -(10**100))).to be false
      end

      it "validates large floats" do
        schema = { "type" => "number", "minimum" => 0 }
        expect(backend.valid?(schema, 1.0e+308)).to be true
      end

      it "handles BigDecimal values" do
        require "bigdecimal"
        schema = { "type" => "number", "minimum" => 0 }
        expect(backend.valid?(schema, BigDecimal("99999999999999999999.5"))).to be true
        expect(backend.valid?(schema, BigDecimal("-1.5"))).to be false
      end

      {
        "1e9999" => "1#{'0' * 9999}.0",
        "1e10000" => "0.1e+10001",
        "1e2000000" => "0.1e+2000001"
      }.each do |number, text|
        it "compares BigDecimal(#{number.inspect})" do
          value = BigDecimal(number)
          expect(backend.valid?({ "type" => "integer", "minimum" => 0 }, value)).to be true
          expect(backend.valid?({ "type" => "integer", "minimum" => 0 }, -value)).to be false
          expect(backend.valid?({ "multipleOf" => 7 }, value)).to be false
          expect(backend.each_error({ "maximum" => 5 }, value).map(&:message))
            .to eq(["#{text} is greater than the maximum of 5"])
        end
      end

      it "compares a BigDecimal with a large negative exponent" do
        value = BigDecimal("1e-2000000")
        expect(backend.valid?({ "type" => "number", "minimum" => 0 }, value)).to be true
        expect(backend.valid?({ "type" => "number", "minimum" => 0 }, -value)).to be false
        expect(backend.each_error({ "type" => "integer", "minimum" => 0 }, value).map(&:message))
          .to eq(["0.1e-1999999 is not of type \"integer\""])
      end

      it "handles BigDecimal values nested in input data" do
        require "bigdecimal"
        schema = {
          "type" => "object",
          "properties" => { "price" => { "type" => "number", "minimum" => 0 } },
          "required" => ["price"]
        }
        expect(backend.valid?(schema, { "price" => BigDecimal("1234567890.123456789") })).to be true
      end
    end
  end

  it "compares with a BigDecimal with a large exponent in a schema" do
    limit = BigDecimal("1e2000000")
    expect(JSONSchema.valid?({ "const" => limit }, limit)).to be true
    expect(JSONSchema.valid?({ "maximum" => limit }, 5)).to be true
    expect(JSONSchema.each_error({ "minimum" => limit }, 5).map(&:message))
      .to eq(["5 is less than the minimum of 0.1e+2000001"])
  end

  it "reads a BigDecimal when the library is loaded after an earlier validation" do
    script = <<~RUBY
      begin
        JSONSchema.valid?({}, Time.now)
      rescue TypeError => e
        puts e.message, defined?(BigDecimal).inspect
      end
      require "bigdecimal"
      puts JSONSchema.valid?({ "maximum" => 1 }, BigDecimal("0.5")), JSONSchema.valid?({ "maximum" => 1 }, BigDecimal("1.5"))
    RUBY
    command = [RbConfig.ruby, "-I", File.expand_path("../lib", __dir__), "-r", "jsonschema_rs", "-e", script]
    output = IO.popen(command, err: %i[child out], &:read)
    expect(output.lines(chomp: true)).to eq(["Unsupported type: 'Time'", "nil", "true", "false"])
  end

  # Integers beyond the i64/u64 range stay exact only with `arbitrary-precision`, which the compiled
  # suite does not enable.
  it "compares integers just outside the i64/u64 range exactly against limits" do
    min_i64 = -(2**63)
    expect(JSONSchema.valid?({ "minimum" => min_i64 }, min_i64 - 1)).to be false
    expect(JSONSchema.valid?({ "minimum" => min_i64 }, min_i64 - 999)).to be false
    expect(JSONSchema.valid?({ "exclusiveMaximum" => min_i64 }, min_i64 - 1)).to be true
    max_u64 = (2**64) - 1
    expect(JSONSchema.valid?({ "minimum" => max_u64 }, max_u64 + 1)).to be true
    expect(JSONSchema.valid?({ "maximum" => max_u64 }, max_u64 + 1)).to be false
  end

  # Whole floats past 2^53 in the schema hold the integer they are, not their shortest text.
  [
    [{ "maximum" => 2.0**55 }, (2**55) + 1, false],
    [{ "exclusiveMaximum" => 2.0**55 }, 2**55, false],
    [{ "exclusiveMinimum" => 2.0**55 }, (2**55) + 1, true],
    [{ "const" => 2.0**55 }, 2**55, true],
    [{ "enum" => [2.0**55] }, 2**55, true],
    [{ "multipleOf" => 2.0**62 }, 2**62, true],
    [{ "minimum" => -(2.0**55) }, -(2**55) - 1, false],
    [{ "const" => -(2.0**55) }, -(2**55), true],
    [{ "maximum" => 2.0**52 }, (2**52) + 1, false],
    [{ "const" => 2.0**52 }, 2**52, true]
  ].each do |schema, instance, expected|
    it "judges #{instance} against #{schema} as #{expected}" do
      expect(JSONSchema.valid?(schema, instance)).to be expected
    end
  end

  [2.0**55, -(2.0**55), 2.0**62].each do |value|
    it "returns #{value} from the schema as the same Float" do
      expect { JSONSchema.validate!({ "const" => value }, 0) }.to raise_error(JSONSchema::ValidationError) do |error|
        actual = error.kind.value[:expected_value]
        expect(actual).to be_a(Float)
        expect(actual).to eq(value)
      end
    end
  end

  it "preserves large integer precision in ValidationError#instance" do
    value = 10**100
    expect { JSONSchema.validate!({ "type" => "string" }, value) }.to raise_error(JSONSchema::ValidationError) do |error|
      expect(error.instance).to eq(value)
      expect(error.instance).to be_a(Integer)
    end
  end

  it "preserves decimal precision in ValidationErrorKind values" do
    require "bigdecimal"
    expected = BigDecimal("12345678901234567890.12345678901234567890")
    expect { JSONSchema.validate!({ "const" => expected }, 0) }.to raise_error(JSONSchema::ValidationError) do |error|
      actual = error.kind.value[:expected_value]
      expect(actual).to be_a(BigDecimal)
      expect(actual.to_s("F")).to eq(expected.to_s("F"))
    end
  end
end

RSpec.describe "Symbol-keyed schemas" do
  it "validates with symbol keys in schema" do
    schema = { type: "string" }
    expect(JSONSchema.valid?(schema, "hello")).to be true
    expect(JSONSchema.valid?(schema, 42)).to be false
  end

  it "validates with nested symbol keys" do
    schema = {
      type: "object",
      properties: {
        name: { type: "string" }
      },
      required: ["name"]
    }
    validator = JSONSchema.validator_for(schema)
    expect(validator.valid?({ "name" => "Alice" })).to be true
    expect(validator.valid?({})).to be false
  end

  it "validates with mixed string and symbol keys" do
    schema = { "type" => "object", properties: { name: { "type" => "string" } } }
    expect(JSONSchema.valid?(schema, { "name" => "Alice" })).to be true
  end
end

RSpec.describe "JSON string schema input" do
  describe ".valid?" do
    [
      ['{"type":"integer"}', 42, true],
      ['{"type":"integer"}', "hello", false],
      ['{"type":"string","minLength":3}', "hello", true],
      ['{"type":"string","minLength":3}', "hi", false],
      ["true", "anything", true],
      ["false", "anything", false]
    ].each do |(schema, instance, expected)|
      it "returns #{expected} for schema=#{schema.inspect}, instance=#{instance.inspect}" do
        expect(JSONSchema.valid?(schema, instance)).to eq(expected)
      end
    end

    # Non-JSON strings fall back to a string value, which is not a valid schema type
    it "raises for non-JSON string as schema" do
      expect { JSONSchema.valid?("not json", "anything") }.to raise_error(ArgumentError)
    end
  end

  describe ".validate!" do
    it "accepts JSON string schema" do
      expect(JSONSchema.validate!('{"type":"string"}', "hello")).to be_nil
    end

    it "raises for invalid instance with JSON string schema" do
      expect { JSONSchema.validate!('{"type":"string"}', 42) }.to raise_error(JSONSchema::ValidationError)
    end
  end

  describe ".each_error" do
    it "returns errors with JSON string schema" do
      errors = JSONSchema.each_error('{"type":"string"}', 42).to_a
      expect(errors).not_to be_empty
      expect(errors.first).to be_a(JSONSchema::ValidationError)
    end
  end

  describe ".evaluate" do
    it "evaluates with JSON string schema" do
      eval = JSONSchema.evaluate('{"type":"string"}', "hello")
      expect(eval.valid?).to be true
    end
  end

  describe ".validator_for" do
    it "creates validator from JSON string schema" do
      validator = JSONSchema.validator_for('{"type":"integer"}')
      expect(validator.valid?(42)).to be true
      expect(validator.valid?("hello")).to be false
    end
  end

  describe "draft-specific validators" do
    [
      JSONSchema::Draft4Validator,
      JSONSchema::Draft6Validator,
      JSONSchema::Draft7Validator,
      JSONSchema::Draft201909Validator,
      JSONSchema::Draft202012Validator
    ].each do |klass|
      it "#{klass} accepts JSON string schema" do
        validator = klass.new('{"type":"string"}')
        expect(validator.valid?("hello")).to be true
        expect(validator.valid?(42)).to be false
      end
    end
  end

  describe "Meta" do
    it "validates JSON string schema with Meta.valid?" do
      expect(JSONSchema::Meta.valid?('{"type":"string"}')).to be true
    end

    it "validates JSON string schema with Meta.validate!" do
      expect(JSONSchema::Meta.validate!('{"type":"string"}')).to be_nil
    end
  end
end

RSpec.describe "Retriever error handling" do
  it "raises ArgumentError when retriever returns nil" do
    retriever = ->(_uri) {}
    schema = { "$ref" => "https://example.com/missing.json" }
    expect do
      JSONSchema.validator_for(schema, retriever: retriever)
    end.to raise_error(ArgumentError, /Retriever returned nil/)
  end

  it "raises error when retriever raises" do
    retriever = ->(_uri) { raise "Network error" }
    schema = { "$ref" => "https://example.com/failing.json" }
    expect do
      JSONSchema.validator_for(schema, retriever: retriever)
    end.to raise_error(ArgumentError, /Network error/)
  end

  it "handles circular $ref in retrieved schemas" do
    retriever = lambda do |uri|
      case uri
      when "https://example.com/person.json"
        {
          "type" => "object",
          "properties" => {
            "name" => { "type" => "string" },
            "friend" => { "$ref" => "https://example.com/person.json" }
          },
          "required" => ["name"]
        }
      end
    end

    validator = JSONSchema.validator_for(
      { "$ref" => "https://example.com/person.json" },
      retriever: retriever
    )
    expect(validator.valid?({ "name" => "Alice", "friend" => { "name" => "Bob" } })).to be true
    expect(validator.valid?({ "name" => "Alice", "friend" => {} })).to be false
  end

  it "resolves relative $ref paths via base_uri" do
    retriever = lambda do |uri|
      case uri
      when "https://example.com/schemas/b.json"
        { "type" => "string" }
      end
    end

    validator = JSONSchema.validator_for(
      { "$ref" => "./b.json" },
      base_uri: "https://example.com/schemas/a.json",
      retriever: retriever
    )
    expect(validator.valid?("hello")).to be true
    expect(validator.valid?(42)).to be false
  end
end

RSpec.describe "Custom keywords" do
  it "passes correct arguments to keyword initializer" do
    received = nil
    keyword_class = Class.new do
      define_method(:initialize) do |parent_schema, value, schema_path|
        received = { parent_schema: parent_schema, value: value, schema_path: schema_path }
      end
      define_method(:validate) { |_instance| nil }
    end

    schema = { "type" => "integer", "myKeyword" => 42 }
    JSONSchema.validator_for({ "properties" => { "200" => schema } }, keywords: { "myKeyword" => keyword_class })

    expect(received[:parent_schema]).to eq(schema)
    expect(received[:value]).to eq(42)
    expect(received[:schema_path]).to eq(%w[properties 200 myKeyword])
  end
end

RSpec.describe JSONSchema::ValidationError do
  describe "#instance for basic types" do
    {
      "string" => ["hello", { "type" => "integer" }],
      "hash" => [{ "a" => 1 }, { "type" => "string" }],
      "array" => [[1, 2], { "type" => "string" }],
      "nil" => [nil, { "type" => "string" }],
      "boolean" => [true, { "type" => "string" }]
    }.each do |type_name, (value, schema)|
      it "preserves #{type_name} instance value" do
        expect { JSONSchema.validate!(schema, value) }
          .to raise_error(JSONSchema::ValidationError) { |e| expect(e.instance).to eq(value) }
      end
    end
  end

  describe "#evaluation_path" do
    it "returns evaluation path as array and JSON Pointer" do
      schema = {
        "type" => "object",
        "properties" => { "200" => { "$ref" => "#/$defs/1" } },
        "$defs" => { "1" => { "type" => "string" } }
      }
      begin
        JSONSchema.validate!(schema, { "200" => 123 })
        raise "Expected ValidationError"
      rescue JSONSchema::ValidationError => e
        expect(e.schema_path).to eq(["$defs", "1", "type"])
        expect(e.evaluation_path).to eq(["properties", "200", "$ref", "type"])
        expect(e.evaluation_path_pointer).to eq("/properties/200/$ref/type")
      end
    end
  end

  describe "#inspect" do
    it "returns formatted inspection string" do
      error = JSONSchema.each_error({ "type" => "string" }, 42).first
      expect(error.inspect).to eq('#<JSONSchema::ValidationError: 42 is not of type "string">')
    end

    it "falls back to the exception message when constructed in Ruby" do
      error = JSONSchema::ValidationError.new("msg")
      expect(error.message).to eq("msg")
      expect(error.inspect).to eq("#<JSONSchema::ValidationError: msg>")
    end
  end

  describe "#to_s" do
    it "returns the message" do
      error = JSONSchema.each_error({ "type" => "string" }, 42).first
      expect(error.to_s).to eq(error.message)
    end
  end
end

RSpec.describe "Boolean schemas" do
  it "validates with boolean true schema" do
    expect(JSONSchema.valid?(true, "anything")).to be true
    expect(JSONSchema.valid?(true, 42)).to be true
  end

  it "rejects all instances with boolean false schema" do
    expect(JSONSchema.valid?(false, "anything")).to be false
  end
end

RSpec.describe "draft: keyword argument on module-level functions" do
  it "accepts draft on valid?" do
    schema = { "type" => "string" }
    expect(JSONSchema.valid?(schema, "hello", draft: :draft7)).to be true
    expect(JSONSchema.valid?(schema, 42, draft: :draft4)).to be false
  end

  it "accepts draft on validate!" do
    schema = { "type" => "string" }
    expect(JSONSchema.validate!(schema, "hello", draft: :draft7)).to be_nil
  end

  it "accepts draft on each_error" do
    schema = { "type" => "string" }
    errors = JSONSchema.each_error(schema, 42, draft: :draft7)
    expect(errors).not_to be_empty
  end

  it "accepts draft on evaluate" do
    schema = { "type" => "string" }
    result = JSONSchema.evaluate(schema, "hello", draft: :draft7)
    expect(result.valid?).to be true
  end
end

RSpec.describe "Type coercion errors" do
  BACKENDS.each do |backend_name, backend|
    context "with the #{backend_name} backend" do
      it "raises for NaN as instance value" do
        expect { backend.valid?({ "type" => "number" }, Float::NAN) }
          .to raise_error(ArgumentError, /NaN/)
      end

      it "raises for Infinity as instance value" do
        expect { backend.valid?({ "type" => "number" }, Float::INFINITY) }
          .to raise_error(ArgumentError, /Infinity/)
      end

      it "raises for unsupported types" do
        expect { backend.valid?({ "type" => "string" }, /regex/) }
          .to raise_error(TypeError, /Unsupported type/)
      end

      it "raises for non-string hash keys" do
        schema = { "type" => "object", "properties" => { "name" => { "type" => "string" } }, "required" => ["name"] }
        expect { backend.validate!(schema, { "name" => "x", 1 => 2 }) }
          .to raise_error(TypeError, /Hash keys must be strings or symbols. Got 'Integer'/)
      end

      # Keys are checked where validation reads them
      [{ 1 => 2 }, { "a" => { 1 => 2 } }].each do |instance|
        it "accepts unread non-string hash keys in #{instance.inspect}" do
          expect(backend.valid?({ "type" => "object" }, instance)).to be(true)
        end
      end

      it "raises for strings that are not valid UTF-8" do
        value = "\xFF".dup.force_encoding(Encoding::ASCII_8BIT)
        expect { backend.each_error({ "type" => "string" }, value) }
          .to raise_error(EncodingError, /String is not valid UTF-8/)
      end
    end
  end

  [{ "type" => "null" }, { "type" => "number" }, { "minLength" => 1 }, { "maxLength" => 1 }].each do |property|
    it "raises for an unsupported type nested under #{property.inspect}" do
      schema = { "properties" => { "a" => property } }
      expect { JSONSchema.valid?(schema, { "a" => Object.new }) }
        .to raise_error(TypeError, /Unsupported type: 'Object'/)
    end
  end
end

RSpec.describe "Unreadable values while enumerators are suspended" do
  schema = { "allOf" => [{ "properties" => { "x" => { "maxLength" => 3 } } }, { "k" => 1 }] }
  # The unreadable value is read before the first error is yielded
  failing = { "allOf" => [{ "properties" => { "x" => { "maxLength" => 3 } } }, { "type" => "string" }] }
  finish = lambda do |enumerator|
    enumerator.next
  rescue StopIteration
    "finished"
  rescue TypeError => e
    e.message
  end
  suspend = lambda { |instance|
    JSONSchema.validator_for(failing).to_enum(:each_error, instance).tap(&:next)
  }

  {
    "valid?" => ->(validator, instance) { validator.valid?(instance) },
    "validate!" => ->(validator, instance) { validator.validate!(instance) },
    "each_error" => ->(validator, instance) { validator.each_error(instance) },
    "each_error with a block" => ->(validator, instance) { validator.each_error(instance) { |error| error } },
    "evaluate" => ->(validator, instance) { validator.evaluate(instance) }
  }.each do |name, call|
    { "a readable" => "abc", "an unreadable" => /regex/ }.each do |description, value|
      it "raises from #{name} when a keyword starts an enumerator over #{description} value" do
        suspended = []
        keyword = Class.new do
          define_method(:initialize) { |_parent_schema, _value, _schema_path| nil }
          define_method(:validate) { |_instance| suspended << suspend.call({ "x" => value }) }
        end
        validator = JSONSchema.validator_for(schema, keywords: { "k" => keyword })

        expect { call.call(validator, { "x" => Object.new }) }.to raise_error(TypeError, "Unsupported type: 'Object'")
        expect { call.call(validator, { "x" => "abc" }) }.not_to raise_error
        expected = value == "abc" ? "finished" : "Unsupported type: 'Regexp'"
        expect(suspended.map(&finish)).to eq([expected, expected])
      end
    end

    it "raises from #{name} when a keyword finishes an enumerator started earlier" do
      outcomes = []
      suspended = [suspend.call({ "x" => /regex/ }), suspend.call({ "x" => "abc" })]
      keyword = Class.new do
        define_method(:initialize) { |_parent_schema, _value, _schema_path| nil }
        define_method(:validate) { |_instance| outcomes << finish.call(suspended.shift) }
      end
      validator = JSONSchema.validator_for(schema, keywords: { "k" => keyword })

      expect { call.call(validator, { "x" => Object.new }) }.to raise_error(TypeError, "Unsupported type: 'Object'")
      expect { call.call(validator, { "x" => "abc" }) }.not_to raise_error
      expect(outcomes).to eq(["Unsupported type: 'Regexp'", "finished"])
    end
  end

  [0, 1, 2].permutation.each do |order|
    it "raises from the enumerator that read the value when they finish in order #{order}" do
      enumerators = [Object.new, "abc", /regex/].map { |value| suspend.call({ "x" => value }) }
      outcomes = order.to_h { |index| [index, finish.call(enumerators[index])] }
      expect(outcomes).to eq({ 0 => "Unsupported type: 'Object'", 1 => "finished", 2 => "Unsupported type: 'Regexp'" })
    end
  end
end

RSpec.describe "Invalid option types" do
  it "raises TypeError for invalid pattern_options" do
    expect { JSONSchema.validator_for({ "type" => "string" }, pattern_options: "bad") }
      .to raise_error(TypeError, /pattern_options must be/)
  end

  it "raises TypeError for invalid email_options" do
    expect { JSONSchema.validator_for({ "type" => "string" }, email_options: "bad") }
      .to raise_error(TypeError, /email_options must be/)
  end

  it "raises TypeError for invalid http_options" do
    expect { JSONSchema.validator_for({ "type" => "string" }, http_options: "bad") }
      .to raise_error(TypeError, /http_options must be/)
  end

  it "raises TypeError for invalid registry" do
    expect { JSONSchema.validator_for({ "type" => "string" }, registry: "bad") }
      .to raise_error(TypeError, /registry must be/)
  end
end

RSpec.describe "Custom keywords" do
  it "raises error for keyword class missing validate method" do
    klass = Class.new do
      def initialize(parent_schema, value, schema_path); end
    end
    expect { JSONSchema.validator_for({ "myKeyword" => true }, keywords: { "myKeyword" => klass }) }
      .to raise_error(TypeError, /must define a 'validate' instance method/)
  end
end

RSpec.describe "Custom formats" do
  it "raises TypeError for non-callable format checker" do
    expect do
      JSONSchema.validator_for(
        { "type" => "string", "format" => "my-format" },
        validate_formats: true,
        formats: { "my-format" => "not callable" }
      )
    end.to raise_error(TypeError, /must be a callable/)
  end

  it "raises TypeError for a Method" do
    formats = { "my-format" => "abc".method(:include?) }
    expect { JSONSchema.validator_for({ "format" => "my-format" }, validate_formats: true, formats: formats) }
      .to raise_error(TypeError, "Failed to convert format checker 'my-format' to Proc")
  end
end

RSpec.describe JSONSchema::Registry do
  it "raises for invalid resource pair" do
    expect { JSONSchema::Registry.new([[1]]) }
      .to raise_error(ArgumentError, /must be a \[uri, schema\] pair/)
  end

  it "accepts draft keyword argument" do
    registry = JSONSchema::Registry.new(
      [["https://example.com/s.json", { "type" => "string" }]],
      draft: :draft7
    )
    validator = JSONSchema.validator_for(
      { "$ref" => "https://example.com/s.json" },
      registry: registry
    )
    expect(validator.valid?("hello")).to be true
  end

  it "keeps retriever callback alive while resolving refs during construction" do
    LIFETIME_STRESS_ITERATIONS.times do |iteration|
      retrieved_uris = []
      retriever = lambda do |uri|
        retrieved_uris << uri
        case uri
        when "https://example.com/first.json"
          GC.start(full_mark: true, immediate_sweep: true)
          GC.compact if GC.respond_to?(:compact)
          { "$ref" => "https://example.com/second.json" }
        when "https://example.com/second.json"
          { "type" => "string" }
        else
          raise "Unexpected URI: #{uri}"
        end
      end
      retriever_ref = WeakRef.new(retriever)
      registry = JSONSchema::Registry.new(
        [["https://example.com/root.json", { "$ref" => "https://example.com/first.json" }]],
        retriever: retriever
      )

      expect(retrieved_uris).to eq(["https://example.com/first.json", "https://example.com/second.json"]),
                                "retriever failed during construction on iteration #{iteration}"
      expect(retriever_ref.weakref_alive?).to be(true),
                                              "retriever proc was collected during construction on iteration #{iteration}"
      expect(
        JSONSchema.valid?({ "$ref" => "https://example.com/root.json" }, "hello", registry: registry)
      ).to be true
    end
  end

  it "has inspect output" do
    registry = JSONSchema::Registry.new([])
    expect(registry.inspect).to eq("#<JSONSchema::Registry>")
  end
end

RSpec.describe "draft: symbol validation errors" do
  it "raises TypeError for non-symbol draft" do
    expect { JSONSchema.valid?({ "type" => "string" }, "hello", draft: 7) }
      .to raise_error(TypeError, /draft must be a Symbol/)
  end

  it "raises ArgumentError for unknown draft symbol" do
    expect { JSONSchema.valid?({ "type" => "string" }, "hello", draft: :draft99) }
      .to raise_error(ArgumentError, /Unknown draft/)
  end

  it "raises ArgumentError for a draft symbol that is not valid UTF-8" do
    expect { JSONSchema.valid?({ "type" => "string" }, "hello", draft: "\xFF".b.to_sym) }
      .to raise_error(ArgumentError, "Failed to read draft symbol name")
  end
end

RSpec.describe "Masking" do
  it "masks nested object values" do
    schema = {
      "type" => "object",
      "properties" => {
        "user" => {
          "type" => "object",
          "properties" => { "name" => { "type" => "string" } }
        }
      }
    }
    validator = JSONSchema.validator_for(schema, mask: "[MASKED]")
    begin
      validator.validate!({ "user" => { "name" => 42 } })
      raise "Expected ValidationError"
    rescue JSONSchema::ValidationError => e
      expect(e.message).not_to include("42")
      expect(e.message).to include("[MASKED]")
    end
  end

  it "masks array item values" do
    schema = { "type" => "array", "items" => { "type" => "string" } }
    validator = JSONSchema.validator_for(schema, mask: "[MASKED]")
    errors = validator.each_error([42]).to_a
    expect(errors).not_to be_empty
    errors.each do |error|
      expect(error.message).not_to include("42")
      expect(error.message).to include("[MASKED]")
    end
  end

  it "masks property names rejected by propertyNames" do
    errors = JSONSchema.each_error({ "propertyNames" => { "maxLength" => 3 } }, { "abcd" => 1 }, mask: "***").to_a
    expect(errors.map { |error| [error.message, error.kind.value] }).to eq(
      [["*** is longer than 3 characters", { error: "*** is longer than 3 characters" }]]
    )
  end
end

RSpec.describe "Native instance validation" do
  BACKENDS.each do |backend_name, backend|
    it "validates self-referential hashes with the #{backend_name} backend" do
      schema = {
        "$defs" => { "node" => { "type" => "object", "additionalProperties" => { "$ref" => "#/$defs/node" } } },
        "$ref" => "#/$defs/node"
      }
      instance = {}
      instance["foo"] = instance
      expect(backend.valid?(schema, instance)).to be true
    end

    it "validates self-referential arrays with the #{backend_name} backend" do
      schema = {
        "$defs" => { "node" => { "type" => "array", "items" => { "$ref" => "#/$defs/node" } } },
        "$ref" => "#/$defs/node"
      }
      instance = []
      instance << instance
      expect(backend.valid?(schema, instance)).to be true
    end

    it "validates self-referential arrays through `unevaluatedItems` with the #{backend_name} backend" do
      schema = {
        "if" => { "prefixItems" => [{ "$ref" => "#/$defs/a" }], "minItems" => 0 },
        "unevaluatedItems" => {},
        "$defs" => { "a" => { "anyOf" => [{ "$ref" => "#" }], "unevaluatedItems" => {} } }
      }
      instance = []
      instance << instance
      expect(backend.valid?(schema, instance)).to be true
    end

    it "validates self-referential hashes through `oneOf` with the #{backend_name} backend" do
      schema = {
        "additionalProperties" => { "oneOf" => [{ "type" => "string" }, { "$ref" => "#" }] },
        "type" => "object"
      }
      instance = { "a" => "b" }
      instance["c"] = instance
      expect(backend.valid?(schema, instance)).to be true
      instance["a"] = 1
      expect(backend.valid?(schema, instance)).to be false
    end

    it "validates self-referential arrays through `oneOf` with the #{backend_name} backend" do
      schema = {
        "items" => { "oneOf" => [{ "type" => "string" }, { "$ref" => "#" }] },
        "type" => "array"
      }
      instance = ["a"]
      instance << instance
      expect(backend.valid?(schema, instance)).to be true
      instance << 1
      expect(backend.valid?(schema, instance)).to be false
    end

    it "validates self-referential arrays through `$recursiveRef` with the #{backend_name} backend" do
      schema = {
        "$schema" => "https://json-schema.org/draft/2019-09/schema",
        "$recursiveAnchor" => true,
        "anyOf" => [{ "items" => [{ "$recursiveRef" => "#" }] }],
        "unevaluatedItems" => false
      }
      instance = []
      instance << instance
      expect(backend.valid?(schema, instance)).to be true
      instance << 1
      expect(backend.valid?(schema, instance)).to be false
    end

    it "validates self-referential hashes through `$recursiveRef` with the #{backend_name} backend" do
      schema = {
        "$schema" => "https://json-schema.org/draft/2019-09/schema",
        "$recursiveAnchor" => true,
        "anyOf" => [{ "properties" => { "x" => { "$recursiveRef" => "#" } } }],
        "unevaluatedProperties" => false
      }
      instance = {}
      instance["x"] = instance
      expect(backend.valid?(schema, instance)).to be true
      instance["y"] = 1
      expect(backend.valid?(schema, instance)).to be false
    end

    it "reports errors for self-referential hashes without materializing them with the #{backend_name} backend" do
      schema = {
        "$defs" => {
          "node" => {
            "type" => "object",
            "additionalProperties" => { "$ref" => "#/$defs/node" },
            "propertyNames" => { "maxLength" => 3 }
          }
        },
        "$ref" => "#/$defs/node"
      }
      instance = {}
      instance["foo"] = instance
      expect(backend.valid?(schema, instance)).to be true

      instance["toolong"] = {}
      expect(backend.valid?(schema, instance)).to be false
    end

    it "validates symbol-keyed instances with the #{backend_name} backend" do
      schema = { "type" => "object", "properties" => { "name" => { "type" => "string" } }, "required" => ["name"] }
      expect(backend.valid?(schema, { name: "Alice" })).to be true
      expect(backend.valid?(schema, { name: 42 })).to be false
      expect(backend.valid?(schema, {})).to be false
    end
  end

  it "checks symbol keys against propertyNames" do
    schema = { "propertyNames" => { "maxLength" => 3 } }
    expect(JSONSchema.valid?(schema, { abc: 1 })).to be true
    expect(JSONSchema.valid?(schema, { abcd: 1 })).to be false
    expect(JSONSchema.each_error(schema, { abc: 1, abcd: 1 }).map(&:message))
      .to eq(['"abcd" is longer than 3 characters'])
  end
end

RSpec.describe "GC compaction", compaction: true do
  it "keeps validators working across GC.compact" do
    schema = {
      "type" => "object",
      "properties" => { "name" => { "type" => "string" }, "años" => { "type" => "integer" } },
      "required" => ["name"]
    }
    validator = JSONSchema.validator_for(schema)
    expect(validator.valid?({ "name" => "Alice", "años" => 1 })).to be true

    GC.verify_compaction_references(expand_heap: false, toward: :empty)

    expect(validator.valid?({ "name" => "Alice", "años" => 1 })).to be true
    expect(validator.valid?({ "name" => "Alice", "años" => "x" })).to be false
    expect(validator.valid?({ "años" => 1 })).to be false
    expect(validator.valid?({ name: "Alice", años: 1 })).to be true
  end

  it "keeps BigDecimal instances valid across GC.compact" do
    require "bigdecimal"
    validator = JSONSchema.validator_for({ "type" => "number", "minimum" => 1 })
    expect(validator.valid?(BigDecimal("1.5"))).to be true

    GC.verify_compaction_references(expand_heap: false, toward: :empty)

    expect(validator.valid?(BigDecimal("1.5"))).to be true
    expect(validator.valid?(BigDecimal("0.5"))).to be false
  end

  [4, 20].each do |size|
    it "serializes a hash with #{size} strings to canonical JSON while its values move" do
      strings = (10...(10 + size)).to_h { |i| ["k#{i}", "v#{i}"] }
      compactor = TracePoint.new(:c_call) do |event|
        GC.verify_compaction_references(expand_heap: false, toward: :empty) if event.method_id == :frac
      end
      text = compactor.enable { JSONSchema::Canonical::JSON.to_string({ "a" => BigDecimal("1.5"), **strings }) }
      expect(text).to eq(%({"a":1.5,#{strings.map { |key, string| %("#{key}":"#{string}") }.join(',')}}))
    end
  end
end

# Detection needs repeated movement, so this is a count, not a single compaction.
COMPACTION_KEYS = 8

RSpec.describe "GC compaction during validation", compaction: true do
  it "survives object movement triggered from inside a format checker" do
    schema = {
      "type" => "object",
      "additionalProperties" => { "type" => "string", "format" => "compactor" }
    }
    instance = (1..COMPACTION_KEYS).to_h { |i| ["key#{i}", "value#{i}"] }
    compactor = lambda do |_value|
      GC.verify_compaction_references(expand_heap: false, toward: :empty)
      true
    end

    expect(JSONSchema.valid?(schema, instance, formats: { "compactor" => compactor },
                                               validate_formats: true)).to be true
  end
end

RSpec.describe "GC compaction with borrowed property names", compaction: true do
  it "survives movement while evaluated names are retained" do
    schema = {
      "allOf" => [{ "properties" => { "aa" => true, "bb" => true } }],
      "unevaluatedProperties" => { "type" => "string", "format" => "compactor" }
    }
    instance = { "aa" => "x", "bb" => "y" }
    (1..COMPACTION_KEYS).each { |i| instance["k#{i}"] = "v#{i}" }
    compactor = lambda do |_value|
      GC.verify_compaction_references(expand_heap: false, toward: :empty)
      true
    end

    expect(JSONSchema.valid?(schema, instance, formats: { "compactor" => compactor },
                                               validate_formats: true)).to be true
  end
end

RSpec.describe "Instance mutation between validations" do
  it "sees a replaced value" do
    validator = JSONSchema.validator_for({ "type" => "object", "additionalProperties" => { "type" => "string" } })
    instance = { "a" => "x" }
    expect(validator.valid?(instance)).to be true

    instance["a"] = 42
    expect(validator.valid?(instance)).to be false
  end

  it "sees a replaced value in a repeated element" do
    validator = JSONSchema.validator_for({ "type" => "array", "items" => { "type" => "object", "additionalProperties" => { "type" => "string" } } })
    inner = { "k" => "v" }
    expect(validator.valid?([inner, inner])).to be true

    inner["k"] = 1
    expect(validator.valid?([inner, inner])).to be false
  end
end

RSpec.describe "Vocabularies" do
  let(:format_assertion_meta) do
    {
      "$schema" => "https://json-schema.org/draft/2020-12/schema",
      "$id" => "https://example.com/dialect",
      "$vocabulary" => {
        "https://json-schema.org/draft/2020-12/vocab/core" => true,
        "https://json-schema.org/draft/2020-12/vocab/validation" => true,
        "https://json-schema.org/draft/2020-12/vocab/format-assertion" => true
      }
    }
  end

  let(:unknown_vocabulary_meta) do
    {
      "$schema" => "https://json-schema.org/draft/2020-12/schema",
      "$id" => "https://example.com/dialect",
      "$vocabulary" => {
        "https://json-schema.org/draft/2020-12/vocab/core" => true,
        "https://example.com/vocab/made-up" => true
      }
    }
  end

  it "asserts formats when the meta-schema requires format-assertion" do
    registry = JSONSchema::Registry.new([["https://example.com/dialect", format_assertion_meta]])
    schema = { "$schema" => "https://example.com/dialect", "type" => "string", "format" => "date-time" }
    validator = JSONSchema.validator_for(schema, registry: registry)
    expect(validator.valid?("2026-08-22T12:00:00Z")).to be true
    expect(validator.valid?("not-a-date")).to be false
  end

  it "rejects a meta-schema requiring an unknown vocabulary" do
    registry = JSONSchema::Registry.new([["https://example.com/dialect", unknown_vocabulary_meta]])
    schema = { "$schema" => "https://example.com/dialect" }
    expect { JSONSchema.validator_for(schema, registry: registry) }
      .to raise_error(ArgumentError, %r{Unknown vocabulary: 'https://example\.com/vocab/made-up'})
  end

  it "accepts a declared unknown vocabulary" do
    registry = JSONSchema::Registry.new([["https://example.com/dialect", unknown_vocabulary_meta]])
    schema = { "$schema" => "https://example.com/dialect" }
    validator = JSONSchema.validator_for(schema, registry: registry,
                                                 vocabularies: ["https://example.com/vocab/made-up"])
    expect(validator.valid?(1)).to be true
  end
end

RSpec.describe "Unfinished regex matches" do
  # The engine cannot finish the first alternative within the default backtrack limit; the second,
  # `a+!$`, matches
  pattern = "^(?:((a|aa)(?=a?))+$|a+!$)"
  subject_string = "#{'a' * 64}!"
  undecided = "Error executing regex: Max limit for backtracking count exceeded"

  BACKENDS.each do |backend_name, backend|
    context "with the #{backend_name} backend" do
      it "reports a match that decides the outcome as an error" do
        schema = { "not" => { "pattern" => pattern } }
        expect([backend.valid?(schema, subject_string), backend.each_error(schema, subject_string).map(&:message)])
          .to eq([false, [undecided]])
      end

      it "accepts when every outcome of the match is valid" do
        schema = { "anyOf" => [{ "pattern" => pattern }, { "type" => "string" }] }
        expect([backend.valid?(schema, subject_string), backend.each_error(schema, subject_string).map(&:message)])
          .to eq([true, []])
      end
    end
  end
end

RSpec.describe "Evaluation output with several errors under one keyword" do
  it "lists every message" do
    expect(JSONSchema.evaluate({ "required" => %w[a b] }, {}).list).to eq(
      valid: false,
      details: [
        { valid: false, evaluationPath: "", schemaLocation: "", instanceLocation: "" },
        {
          valid: false, evaluationPath: "/required", schemaLocation: "/required", instanceLocation: "",
          errors: { "required" => ['"a" is a required property', '"b" is a required property'] }
        }
      ]
    )
  end
end

RSpec.describe "A retriever result with no JSON form" do
  it "raises ArgumentError" do
    retriever = ->(_uri) { Object.new }
    expect { JSONSchema.validator_for({ "$ref" => "https://example.com/x.json" }, retriever: retriever) }
      .to raise_error(ArgumentError, "Failed to convert retriever result: TypeError: Unsupported type: 'Object'")
  end
end

RSpec.describe "Content decoded to bytes that are not UTF-8" do
  it "carries the decoding error on the kind" do
    schema = { "contentEncoding" => "base64", "contentMediaType" => "application/json" }
    error = JSONSchema::Draft7Validator.new(schema).each_error("/w==").first
    expect(error.kind.to_h).to eq(
      name: "contentEncoding", value: { error: "invalid utf-8 sequence of 1 bytes from index 0" }
    )
  end
end

RSpec.describe "A format checker that raises" do
  let(:options) { { validate_formats: true, formats: { "x" => ->(_value) { raise ArgumentError, "boom" } } } }
  let(:schema) { { "format" => "x" } }

  {
    "valid?" => ->(target, *args, **kwargs) { target.valid?(*args, **kwargs) },
    "validate!" => ->(target, *args, **kwargs) { target.validate!(*args, **kwargs) },
    "each_error" => ->(target, *args, **kwargs) { target.each_error(*args, **kwargs).to_a },
    "evaluate" => ->(target, *args, **kwargs) { target.evaluate(*args, **kwargs) }
  }.each do |name, call|
    it "surfaces the exception from Validator##{name}" do
      validator = JSONSchema.validator_for(schema, **options)
      expect { call.call(validator, "a") }.to raise_error(ArgumentError, "boom")
    end

    it "surfaces the exception from JsonTextValidator##{name}" do
      validator = JSONSchema::JsonTextValidator.new(schema, **options)
      expect { call.call(validator, '"a"') }.to raise_error(ArgumentError, "boom")
    end

    it "surfaces the exception from JSONSchema.#{name}" do
      expect { call.call(JSONSchema, schema, "a", **options) }.to raise_error(ArgumentError, "boom")
    end
  end

  it "leaves later validations unaffected" do
    validator = JSONSchema.validator_for(schema, **options)
    expect { validator.valid?("a") }.to raise_error(ArgumentError, "boom")
    expect(JSONSchema.valid?({ "type" => "string" }, "a")).to be true
  end
end

RSpec.describe "A custom keyword that raises" do
  it "reports a constructor failure when the schema is built" do
    keyword = Class.new do
      def initialize(*) = raise(ArgumentError, "bad keyword")
      def validate(_instance) = nil
    end
    expect { JSONSchema.validator_for({ "k" => 1 }, keywords: { "k" => keyword }) }
      .to raise_error(ArgumentError, "Failed to instantiate keyword class 'k': bad keyword")
  end

  it "reports an iter_errors failure as one error with its cause" do
    keyword = Class.new do
      def initialize(*); end
      def validate(_instance) = nil
      def iter_errors(_instance) = raise(ArgumentError, "iter boom")
    end
    errors = JSONSchema.validator_for({ "k" => 1 }, keywords: { "k" => keyword }).each_error(1).to_a
    expect(errors.map { |e| [e.message, e.kind.name, e.cause.class] }).to eq([["iter boom", "k", ArgumentError]])
  end

  it "reports a non-exception from iter_errors by its text" do
    keyword = Class.new do
      def initialize(*); end
      def validate(_instance) = nil
      def iter_errors(_instance) = ["first", :second, "\xFF".b]
    end
    errors = JSONSchema.validator_for({ "k" => 1 }, keywords: { "k" => keyword }).each_error(1).to_a
    expect(errors.map { |e| [e.message, e.cause.class, e.cause.message] })
      .to eq([
               ["first", RuntimeError, "first"],
               ["second", RuntimeError, "second"],
               ["custom keyword error", RuntimeError, "custom keyword error"]
             ])
  end
end

RSpec.describe "A retriever that leaves its callback without a StandardError" do
  def outcome(&block)
    catch(:done, &block)
  rescue Exception => e # rubocop:disable Lint/RescueException
    [e.class, e.message]
  end

  uri = "https://example.com/item"
  schema = { "$ref" => uri }

  {
    "validator_for" => ->(retriever) { JSONSchema.validator_for(schema, retriever: retriever) },
    "validator_map_for" => ->(retriever) { JSONSchema.validator_map_for(schema, retriever: retriever) },
    "validator_at" => ->(retriever) { JSONSchema.validator_at(uri, "", retriever: retriever) },
    "bundle" => ->(retriever) { JSONSchema.bundle(schema, retriever: retriever) },
    "dereference" => ->(retriever) { JSONSchema.dereference(schema, retriever: retriever) },
    "Registry.new" => ->(retriever) { JSONSchema::Registry.new([["https://example.com/root", schema]], retriever: retriever) },
    "canonicalize" => ->(retriever) { JSONSchema.canonicalize(schema, retriever: retriever) },
    "find_always_valid" => ->(retriever) { JSONSchema::Canonical.find_always_valid(schema, retriever: retriever) },
    "find_unsatisfiable" => ->(retriever) { JSONSchema::Canonical.find_unsatisfiable(schema, retriever: retriever) }
  }.each do |target_name, call|
    it "passes throw through #{target_name}" do
      expect(outcome { call.call(->(_uri) { throw :done, 7 }) }).to eq(7)
    end
  end

  it "passes Interrupt through" do
    expect(outcome { JSONSchema.validator_for(schema, retriever: ->(_uri) { raise Interrupt, "stop" }) })
      .to eq([Interrupt, "stop"])
  end

  it "is interrupted by Timeout.timeout" do
    expect { Timeout.timeout(0.05) { JSONSchema.validator_for(schema, retriever: ->(_uri) { sleep }) } }
      .to raise_error(Timeout::Error, "execution expired")
  end

  it "ends a killed thread" do
    continued = false
    Thread.new do
      JSONSchema.validator_for(schema, retriever: ->(_uri) { Thread.exit })
      continued = true
    end.join
    expect(continued).to be false
  end

  it "stops at the first reference" do
    retrieved = []
    retriever = lambda do |reference|
      retrieved << reference
      throw :done, 7
    end
    # A meta-schema that cannot be retrieved does not fail the build
    subschemas = Array.new(3) { |index| { "$schema" => "https://example.com/#{index}" } }
    resources = [["https://example.com/root", { "allOf" => subschemas }]]
    result = outcome { JSONSchema::Registry.new(resources, retriever: retriever) }
    expect([result, retrieved.size]).to eq([7, 1])
  end

  it "reports a later StandardError as a failure" do
    expect(outcome { JSONSchema.validator_for(schema, retriever: ->(_uri) { throw :done, 7 }) }).to eq(7)
    expect { JSONSchema.validator_for(schema, retriever: ->(_uri) { raise Timeout::Error, "slow" }) }
      .to raise_error(ArgumentError, "Retriever failed for #{uri}: slow")
  end
end

RSpec.describe "A custom keyword that leaves its method without a StandardError" do
  def keyword(method, &body)
    base = Class.new do
      define_method(:initialize) { |*| nil }
      define_method(:validate) { |_instance| nil }
    end
    Class.new(base) { define_method(method, &body) }
  end

  def outcome(&block)
    catch(:done, &block)
  rescue Exception => e # rubocop:disable Lint/RescueException
    [e.class, e.message]
  end

  exits = {
    "throw" => [->(*) { throw :done, 7 }, 7],
    "Interrupt" => [->(*) { raise Interrupt, "stop" }, [Interrupt, "stop"]]
  }
  targets = {
    "JSONSchema" => ->(name, keywords, &block) { JSONSchema.public_send(name, { "k" => 1 }, 1, keywords: keywords, &block) },
    "Validator" => lambda { |name, keywords, &block|
      JSONSchema.validator_for({ "k" => 1 }, keywords: keywords).public_send(name, 1, &block)
    },
    "JsonTextValidator" => lambda { |name, keywords, &block|
      JSONSchema::JsonTextValidator.new({ "k" => 1 }, keywords: keywords).public_send(name, "1", &block)
    }
  }
  ignore_error = ->(_error) {}

  exits.each do |exit_name, (body, expected)|
    targets.each do |target_name, call|
      [[:valid?, nil], [:validate!, nil], [:each_error, nil], [:each_error, ignore_error], [:evaluate, nil]].each do |name, block|
        it "passes #{exit_name} from validate through #{target_name} #{name}#{' with a block' if block}" do
          keywords = { "k" => keyword(:validate, &body) }
          expect(outcome { call.call(name, keywords, &block) }).to eq(expected)
        end
      end

      [nil, ignore_error].each do |block|
        it "passes #{exit_name} from iter_errors through #{target_name} each_error#{' with a block' if block}" do
          keywords = { "k" => keyword(:iter_errors, &body) }
          expect(outcome { call.call(:each_error, keywords, &block) }).to eq(expected)
        end
      end
    end

    {
      "validator_for" => ->(keywords) { JSONSchema.validator_for({ "k" => 1 }, keywords: keywords) },
      "validator_map_for" => ->(keywords) { JSONSchema.validator_map_for({ "k" => 1 }, keywords: keywords) },
      "validator_at" => lambda { |keywords|
        registry = JSONSchema::Registry.new([["https://example.com/s", { "k" => 1 }]])
        JSONSchema.validator_at("https://example.com/s", "", registry: registry, keywords: keywords)
      },
      "Draft7Validator" => ->(keywords) { JSONSchema::Draft7Validator.new({ "k" => 1 }, keywords: keywords) },
      "JsonTextValidator" => ->(keywords) { JSONSchema::JsonTextValidator.new({ "k" => 1 }, keywords: keywords) },
      "valid?" => ->(keywords) { JSONSchema.valid?({ "k" => 1 }, 1, keywords: keywords) }
    }.each do |target_name, build|
      it "passes #{exit_name} from the constructor through #{target_name}" do
        expect(outcome { build.call({ "k" => keyword(:initialize, &body) }) }).to eq(expected)
      end
    end
  end

  {
    "exit" => [->(*) { exit }, [SystemExit, "exit"]],
    "NotImplementedError" => [->(*) { raise NotImplementedError, "later" }, [NotImplementedError, "later"]]
  }.each do |exit_name, (body, expected)|
    it "passes #{exit_name} through" do
      expect(outcome { JSONSchema.valid?({ "k" => 1 }, 1, keywords: { "k" => keyword(:validate, &body) }) }).to eq(expected)
    end
  end

  it "is interrupted by Timeout.timeout" do
    validator = JSONSchema.validator_for({ "k" => 1 }, keywords: { "k" => keyword(:validate) { |_instance| sleep } })
    expect { Timeout.timeout(0.05) { validator.valid?(1) } }.to raise_error(Timeout::Error, "execution expired")
  end

  it "reports an explicitly raised Timeout::Error as a failure" do
    keywords = { "k" => keyword(:validate) { |_instance| raise Timeout::Error, "slow" } }
    expect { JSONSchema.validate!({ "k" => 1 }, 1, keywords: keywords) }
      .to raise_error(JSONSchema::ValidationError, "slow") { |e| expect(e.cause).to be_a(Timeout::Error) }
  end

  it "ends a killed thread" do
    validator = JSONSchema.validator_for({ "k" => 1 }, keywords: { "k" => keyword(:validate) { |_instance| Thread.exit } })
    continued = false
    Thread.new do
      validator.valid?(1)
      continued = true
    end.join
    expect(continued).to be false
  end

  it "passes a throw through when another value cannot be read" do
    schema = { "properties" => { "a" => { "type" => "string" }, "b" => { "k" => 1 } } }
    keywords = { "k" => keyword(:validate) { |_instance| throw :done, 7 } }
    expect(outcome { JSONSchema.each_error(schema, { "a" => Object.new, "b" => 1 }, keywords: keywords) }).to eq(7)
  end

  it "passes a throw from the text of an iter_errors item through" do
    item = Class.new { define_method(:to_s) { throw :done, 7 } }.new
    keywords = { "k" => keyword(:iter_errors) { |_instance| [item] } }
    expect(outcome { JSONSchema.each_error({ "k" => 1 }, 1, keywords: keywords) }).to eq(7)
  end

  it "leaves the cause of a later failure unaffected" do
    keywords = {
      "a" => keyword(:validate) { |_instance| raise ArgumentError, "a" },
      "b" => keyword(:validate) { |_instance| throw :done, 7 },
      "c" => keyword(:validate) { |_instance| raise KeyError, "c" }
    }
    expect(outcome { JSONSchema.each_error({ "a" => 1, "b" => 1 }, 1, keywords: keywords) }).to eq(7)
    errors = JSONSchema.each_error({ "c" => 1 }, 1, keywords: keywords)
    expect(errors.map { |e| [e.cause.class, e.cause.message] }).to eq([[KeyError, "c"]])
  end
end

RSpec.describe "An error instance that is a Hash subclass" do
  it "is reported in its JSON form" do
    instance = Class.new(Hash).new
    instance["a"] = 1
    expect { JSONSchema.validate!({ "properties" => { "x" => { "type" => "string" } } }, { "x" => instance }) }
      .to raise_error(JSONSchema::ValidationError) { |e|
        expect(e.instance).to eq({ "a" => 1 })
        expect(e.instance).to be_instance_of(Hash)
      }
  end

  it "is not searched for the value of a nested error" do
    nested = [1]
    instance = Class.new(Hash).new
    instance["a"] = nested
    schema = { "additionalProperties" => { "additionalProperties" => { "type" => "string" } } }
    error = JSONSchema.each_error(schema, { "x" => instance }).first
    expect(error.instance).to eq(nested)
    expect(error.instance).not_to equal(nested)
  end
end

RSpec.describe "multipleOf with an integer divisor past u64" do
  {
    BigDecimal("1e-400") => false, BigDecimal("-1e-400") => false, BigDecimal("0.5") => false, 2**65 => true, 0 => true
  }.each do |instance, expected|
    it "answers #{expected} for #{instance.inspect}" do
      expect(JSONSchema.valid?({ "multipleOf" => 2**64 }, instance)).to be expected
    end
  end
end
