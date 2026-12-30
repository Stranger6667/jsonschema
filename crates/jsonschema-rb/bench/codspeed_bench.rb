# frozen_string_literal: true

require "json"
require "jsonschema_rs"

DATA = File.expand_path("../../benchmark/data", __dir__)

CASES = {
  "openapi" => ["openapi.json", "zuora.json"],
  "swagger" => ["swagger.json", "kubernetes.json"],
  "geojson" => ["geojson.json", "canada.json"],
  "citm" => ["citm_catalog_schema.json", "citm_catalog.json"],
  "fhir" => ["fhir.schema.json", "patient-example-d.json"],
  "recursive" => ["recursive_schema.json", "recursive_instance.json"],
  "circular_instance" => ["circular_instance_schema.json", nil]
}.freeze

name = ARGV.fetch(0)
mode = ARGV.fetch(1, "valid")
schema_file, instance_file = CASES.fetch(name)

schema = JSON.parse(File.read(File.join(DATA, schema_file)))
iterations = Integer(ARGV.fetch(2) { ENV.fetch("CODSPEED_ITERS", "10") })
instance = lambda do
  return JSON.parse(File.read(File.join(DATA, instance_file))) if instance_file

  # Each definition refers to the next two, and the instance is its own `a` and `b`.
  {}.tap { |circular| circular.update("a" => circular, "b" => circular) }
end

case mode
when "valid"
  validator = JSONSchema.validator_for(schema)
  instance = instance.call
  iterations.times { validator.valid?(instance) }
when "validate"
  validator = JSONSchema.validator_for(schema)
  instance = instance.call
  iterations.times { validator.validate!(instance) }
when "evaluate"
  validator = JSONSchema.validator_for(schema)
  instance = instance.call
  iterations.times { validator.evaluate(instance).list }
when "text-valid"
  validator = JSONSchema::JsonTextValidator.new(schema)
  text = File.read(File.join(DATA, instance_file))
  iterations.times { validator.valid?(text) }
when "text-validate"
  # One error, on a scalar, in a large document: what building an error costs.
  data = JSON.parse(File.read(File.join(DATA, instance_file)))
  data["info"]["version"] = 1
  validator = JSONSchema::JsonTextValidator.new(schema)
  text = JSON.generate(data)
  iterations.times do
    validator.validate!(text)
  rescue JSONSchema::ValidationError
    nil
  end
when "codegen-valid", "codegen-validate"
  # `JSONSchemaBench` holds a `backend = Magnus` validator per benchmark schema.
  require_relative "support/jsonschema_bench_magnus"
  compiled = JSONSchemaBench.method(:"#{name}_#{mode == 'codegen-valid' ? 'valid?' : 'validate!'}")
  instance = instance.call
  iterations.times { compiled.call(instance) }
when "meta-valid"
  iterations.times { JSONSchema::Meta.valid?(schema) }
when "meta-validate"
  iterations.times { JSONSchema::Meta.validate!(schema) }
else
  raise ArgumentError, "unknown mode: #{mode}"
end
