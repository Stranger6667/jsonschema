# frozen_string_literal: true

require "spec_helper"

RSpec.describe "JSONSchema::Resolver" do
  let(:nested_resources) do
    [
      [
        "https://example.com/address.json",
        {
          "$schema" => "https://json-schema.org/draft/2020-12/schema",
          "type" => "object",
          "properties" => { "street" => { "type" => "string" }, "city" => { "type" => "string" } },
          "required" => %w[street city]
        }
      ],
      [
        "https://example.com/person.json",
        {
          "$schema" => "https://json-schema.org/draft/2020-12/schema",
          "type" => "object",
          "properties" => { "name" => { "type" => "string" }, "address" => { "$ref" => "address.json" } },
          "required" => %w[name address]
        }
      ]
    ]
  end

  let(:anchor_resource) do
    [
      [
        "https://example.com/anchors.json",
        {
          "$schema" => "https://json-schema.org/draft/2020-12/schema",
          "$defs" => {
            "thing" => {
              "$anchor" => "thing",
              "type" => "string"
            }
          }
        }
      ]
    ]
  end

  it "returns base_uri and empty dynamic_scope on creation" do
    registry = JSONSchema::Registry.new(nested_resources)
    resolver = registry.resolver("https://example.com/person.json")

    expect(resolver.base_uri).to eq("https://example.com/person.json")
    expect(resolver.dynamic_scope).to eq([])
  end

  it "looks up local references when the base URI ends with an empty fragment" do
    registry = JSONSchema::Registry.new(anchor_resource)
    resolver = registry.resolver("https://example.com/anchors.json#")
    expect(resolver.base_uri).to eq("https://example.com/anchors.json")

    resolved = resolver.lookup("#/$defs/thing")

    expect(resolved.contents).to eq("$anchor" => "thing", "type" => "string")
    expect(resolved.resolver.base_uri).to eq("https://example.com/anchors.json")
    expect(resolved.resolver.dynamic_scope).to eq(["https://example.com/anchors.json"])
  end

  it "lookup returns contents, follow-up resolver, and draft" do
    registry = JSONSchema::Registry.new(nested_resources)
    root = registry.resolver("https://example.com/person.json")
    resolved_root = root.lookup("")

    expect(resolved_root.contents["properties"]["address"]["$ref"]).to eq("address.json")
    expect(resolved_root.draft).to eq(JSONSchema::Draft202012)
    expect(resolved_root.resolver.base_uri).to eq("https://example.com/person.json")
    expect(resolved_root.resolver.dynamic_scope).to eq(["https://example.com/person.json"])

    ref = resolved_root.contents["properties"]["address"]["$ref"]
    resolved_address = resolved_root.resolver.lookup(ref)

    expect(resolved_address.contents["required"]).to eq(%w[street city])
    expect(resolved_address.resolver.base_uri).to eq("https://example.com/address.json")
    person_uri = "https://example.com/person.json"
    expect(resolved_address.resolver.dynamic_scope).to eq([person_uri, person_uri])
  end

  it "supports retriever-backed resources" do
    retrieve = lambda do |uri|
      return { "type" => "number" } if uri == "https://example.com/dynamic.json"

      raise KeyError, "Schema not found: #{uri}"
    end

    registry = JSONSchema::Registry.new(
      [["https://example.com/inner.json", { "$ref" => "https://example.com/dynamic.json" }]],
      retriever: retrieve
    )

    root = registry.resolver("https://example.com/inner.json")
    resolved_inner = root.lookup("")
    resolved_dynamic = resolved_inner.resolver.lookup(resolved_inner.contents["$ref"])

    expect(resolved_dynamic.contents).to eq({ "type" => "number" })
    expect(resolved_dynamic.resolver.base_uri).to eq("https://example.com/dynamic.json")
  end

  it "keeps resolved contents across garbage collection" do
    schema = { "type" => "string", "title" => "name" }
    registry = JSONSchema::Registry.new([["https://example.com/s.json", schema]], retriever: ->(_uri) {})
    resolved = Array.new(100) { registry.resolver("https://example.com/s.json").lookup("") }
    resolvers = resolved.map(&:resolver)
    GC.start(full_mark: true, immediate_sweep: true)
    # Takes over the memory of whatever was collected
    10_000.times { { "type" => "integer" } }
    expect(resolved.map(&:contents).uniq).to eq([schema])
    expect(resolvers.map { |resolver| resolver.lookup("").contents }.uniq).to eq([schema])
  end

  it "supports JSON pointer and anchor lookups" do
    registry = JSONSchema::Registry.new(anchor_resource)
    resolver = registry.resolver("https://example.com/anchors.json")

    pointer = resolver.lookup("#/$defs/thing")
    anchor = resolver.lookup("#thing")

    expect(pointer.contents).to eq({ "$anchor" => "thing", "type" => "string" })
    expect(anchor.contents).to eq({ "$anchor" => "thing", "type" => "string" })
    expect(anchor.resolver.base_uri).to eq("https://example.com/anchors.json")
  end

  ["https://example.com/root.json", "https://example.com/sub/root.json"].each do |base_uri|
    it "lands a dynamic reference at the $id of its resource from #{base_uri}" do
      registry = JSONSchema::Registry.new(
        [
          [
            "https://example.com/root.json",
            {
              "$id" => "https://example.com/sub/root.json",
              "$defs" => {
                "node" => { "$dynamicAnchor" => "node", "$ref" => "name.json" },
                "tree" => { "$dynamicRef" => "#node" }
              }
            }
          ],
          ["https://example.com/sub/name.json", { "type" => "string" }]
        ]
      )

      tree = registry.resolver(base_uri).lookup("#/$defs/tree")
      node = tree.resolver.lookup_dynamic_ref("#node")

      expect(node.resolver.base_uri).to eq("https://example.com/sub/root.json")
      expect(node.resolver.lookup("name.json").contents).to eq({ "type" => "string" })
    end
  end

  [
    ["lookup", { "$id" => "inner", "$dynamicAnchor" => "item", "type" => "string" }, "https://example.com/inner"],
    ["lookup_dynamic_ref", { "$dynamicAnchor" => "item", "type" => "null" }, "https://example.com/root"]
  ].each do |method, expected, base_uri|
    it "#{method} of a dynamic anchor with the same name in an outer resource" do
      registry = JSONSchema::Registry.new(
        [
          [
            "https://example.com/root",
            {
              "$schema" => "https://json-schema.org/draft/2020-12/schema",
              "$defs" => {
                "outer" => { "$dynamicAnchor" => "item", "type" => "null" },
                "inner" => { "$id" => "inner", "$dynamicAnchor" => "item", "type" => "string" }
              }
            }
          ]
        ]
      )
      resolver = registry.resolver("https://example.com/root")

      resolved = resolver.public_send(method, "inner#item")

      expect(resolved.contents).to eq(expected)
      expect(resolved.resolver.base_uri).to eq(base_uri)
    end
  end

  it "raises ReferencingError for a missing resource" do
    registry = JSONSchema::Registry.new(nested_resources)
    resolver = registry.resolver("https://example.com/person.json")

    expect do
      resolver.lookup("https://example.com/missing.json")
    end.to raise_error(JSONSchema::ReferencingError, /missing\.json/)
  end
end

RSpec.describe JSONSchema::Registry do
  {
    "http://json-schema.org/draft-04/schema#" => JSONSchema::Draft4,
    "http://json-schema.org/draft-06/schema#" => JSONSchema::Draft6,
    "http://json-schema.org/draft-07/schema#" => JSONSchema::Draft7,
    "https://json-schema.org/draft/2019-09/schema" => JSONSchema::Draft201909
  }.each do |dialect, draft|
    it "resolves a #{dialect} resource under its own draft" do
      registry = described_class.new([["https://example.com/s.json", { "$schema" => dialect }]])
      expect(registry.resolver("https://example.com/s.json").lookup("").draft).to eq(draft)
    end
  end

  it "reads a resource without $schema under the draft keyword" do
    registry = described_class.new([["https://example.com/s.json", {}]], draft: :draft7)
    expect(registry.resolver("https://example.com/s.json").lookup("").draft).to eq(JSONSchema::Draft7)
  end

  it "ignores a nil retriever" do
    registry = described_class.new([["https://example.com/s.json", {}]], retriever: nil)
    expect(registry.resolver("https://example.com/s.json").lookup("").contents).to eq({})
  end

  [
    ["a resource that is not a pair", [[["https://example.com/s.json"]]], {}, ArgumentError,
     "Each resource must be a [uri, schema] pair"],
    ["a malformed resource URI", [[["http://[::1", {}]]], {}, ArgumentError,
     "Invalid URI reference 'http://[::1': unexpected character at index 11"],
    ["a retriever that is not callable", [[]], { retriever: 1 }, TypeError,
     "Retriever must be a callable (Proc or Lambda)"],
    [
      "a retriever result with no JSON form",
      [[["https://example.com/s.json", { "$ref" => "https://example.com/x.json" }]]],
      { retriever: ->(_uri) { Object.new } },
      ArgumentError,
      "Resource 'https://example.com/x.json' is not present in a registry and retrieving it failed: " \
      "Failed to convert retriever result: TypeError: Unsupported type: 'Object'"
    ]
  ].each do |label, args, kwargs, error, message|
    it "raises #{error} for #{label}" do
      expect { described_class.new(*args, **kwargs) }.to raise_error(error, message)
    end
  end

  describe "with an Open API document" do
    let(:user) do
      {
        "$id" => "https://example.com/schemas/user",
        "type" => "object",
        "properties" => { "name" => { "$anchor" => "name", "type" => "string" } }
      }
    end
    let(:document) do
      {
        "openapi" => "3.1.0",
        "paths" => {
          "/users" => {
            "get" => {
              "parameters" => [
                { "name" => "limit", "in" => "query", "schema" => { "$anchor" => "limit", "type" => "integer" } }
              ]
            }
          }
        },
        "components" => {
          "schemas" => { "User" => user },
          "examples" => {
            "user" => { "value" => { "$id" => "https://example.com/examples/user", "$anchor" => "example" } }
          }
        }
      }
    end
    let(:resolver) do
      described_class.new([], openapi: [["https://example.com/openapi.json", document]])
                     .resolver("https://example.com/openapi.json")
    end

    it "resolves an anchor in a Schema Object" do
      expect(resolver.lookup("#limit").contents).to eq({ "$anchor" => "limit", "type" => "integer" })
    end

    it "resolves the id of a Schema Object" do
      expect(resolver.lookup("https://example.com/schemas/user").contents).to eq(user)
    end

    it "resolves an anchor inside a Schema Object with an id" do
      expect(resolver.lookup("https://example.com/schemas/user#name").contents)
        .to eq({ "$anchor" => "name", "type" => "string" })
    end

    it "does not resolve an anchor in an example" do
      expect { resolver.lookup("#example") }.to raise_error(JSONSchema::ReferencingError)
    end

    it "does not resolve an id in an example" do
      expect { resolver.lookup("https://example.com/examples/user") }.to raise_error(JSONSchema::ReferencingError)
    end

    it "raises ArgumentError for a document that is not a pair" do
      expect { described_class.new([], openapi: [["https://example.com/openapi.json"]]) }
        .to raise_error(ArgumentError, "Each Open API document must be a [uri, document] pair")
    end

    it "raises ArgumentError for an invalid URI" do
      expect { described_class.new([], openapi: [["not a uri", document]]) }
        .to raise_error(ArgumentError, /Invalid URI reference 'not a uri'/)
    end

    it "raises TypeError for a document entry that is not an array" do
      expect { described_class.new([], openapi: [5]) }.to raise_error(TypeError)
    end

    it "takes nil for no documents" do
      registry = described_class.new([["https://example.com/name.json", { "type" => "string" }]], openapi: nil)
      expect(registry.resolver("https://example.com/name.json").lookup("").contents).to eq({ "type" => "string" })
    end
  end

  describe "Open API documents with $self" do
    let(:document) do
      {
        "openapi" => "3.2.0",
        "$self" => "https://example.com/api/openapi",
        "components" => { "schemas" => { "Limit" => { "$anchor" => "limit", "type" => "integer" } } }
      }
    end
    let(:documents) { [["https://example.com/openapi.json", document]] }

    it "resolves from the registered URI" do
      resolver = described_class.new([], openapi: documents).resolver("https://example.com/openapi.json")
      expect(resolver.lookup("#limit").contents).to eq({ "$anchor" => "limit", "type" => "integer" })
    end

    it "resolves from $self" do
      resolver = described_class.new([], openapi: documents).resolver("https://example.com/api/openapi")
      expect(resolver.lookup("#limit").contents).to eq({ "$anchor" => "limit", "type" => "integer" })
    end

    it "raises ArgumentError when $self names another resource" do
      resources = [["https://example.com/api/openapi", { "type" => "string" }]]
      expect { described_class.new(resources, openapi: documents) }
        .to raise_error(ArgumentError, "Two resources are registered under 'https://example.com/api/openapi'")
    end
  end

  it "raises ArgumentError when a $ref names the $id of two documents" do
    resources = [
      ["https://example.com/a", { "$id" => "https://example.com/shared", "type" => "string" }],
      ["https://example.com/b", { "$id" => "https://example.com/shared", "type" => "integer" }],
      ["https://example.com/c", { "$ref" => "https://example.com/shared" }]
    ]
    expect { described_class.new(resources) }
      .to raise_error(ArgumentError, "Two resources are registered under 'https://example.com/shared'")
  end

  it "resolves references between two documents with one $id" do
    registry = described_class.new([
                                     ["https://example.com/a",
                                      { "$id" => "https://example.com/shared", "$defs" => { "v" => { "type" => "string" } } }],
                                     ["https://example.com/b",
                                      { "$id" => "https://example.com/shared", "$defs" => { "v" => { "type" => "integer" } } }]
                                   ])
    second = registry.resolver("https://example.com/b")
    first = second.lookup("https://example.com/a").resolver
    expect(first.lookup("#/$defs/v").contents).to eq({ "type" => "string" })
    expect(second.lookup("#/$defs/v").contents).to eq({ "type" => "integer" })
  end

  it "raises ArgumentError for a malformed resolver base URI" do
    expect { described_class.new([]).resolver("http://[::1") }
      .to raise_error(ArgumentError, "Invalid URI reference 'http://[::1': unexpected character at index 11")
  end
end
