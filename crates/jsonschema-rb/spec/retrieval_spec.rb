# frozen_string_literal: true

require "json"
require "socket"
require "spec_helper"
require "timeout"
require "tmpdir"
require "weakref"

# The server answers from a thread of this process, so retrieval must not hold the GVL while it waits
RSpec.describe "retrieval from a server in the same process" do
  let(:server) { TCPServer.new("127.0.0.1", 0) }
  let(:schema) { { "$ref" => "http://127.0.0.1:#{server.addr[1]}/item" } }

  around do |example|
    thread = Thread.new do
      loop do
        client = server.accept
        while (line = client.gets) && line != "\r\n"; end
        body = '{"type": "integer"}'
        client.write(
          "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n" \
          "Content-Length: #{body.bytesize}\r\nConnection: close\r\n\r\n#{body}"
        )
        client.close
      end
    end
    example.run
  ensure
    thread.kill
    server.close
  end

  {
    "default" => {},
    "http_options" => { http_options: JSONSchema::HttpOptions.new(timeout: 30.0) }
  }.each do |options_name, options|
    {
      "validator_for" => ->(schema, opts) { JSONSchema.validator_for(schema, **opts).valid?("a") },
      "validator" => ->(schema, opts) { JSONSchema::Draft202012Validator.new(schema, **opts).valid?("a") },
      "valid?" => ->(schema, opts) { JSONSchema.valid?(schema, "a", **opts) }
    }.each do |entry_point, check|
      it "resolves the reference with #{entry_point} (#{options_name})" do
        started = Process.clock_gettime(Process::CLOCK_MONOTONIC)
        expect(check.call(schema, options)).to be false
        expect(Process.clock_gettime(Process::CLOCK_MONOTONIC) - started).to be < 5
      end
    end
  end

  {
    "a Hash" => ->(schema) { schema },
    "JSON text" => ->(schema) { JSON.generate(schema) }
  }.each do |form, convert|
    it "resolves the meta-schema of #{form} with Meta.valid? and Meta.validate!" do
      document = { "$schema" => "http://127.0.0.1:#{server.addr[1]}/meta" }
      schema = convert.call(document)
      expect(JSONSchema::Meta.valid?(schema)).to be false
      expect { JSONSchema::Meta.validate!(schema) }
        .to raise_error(JSONSchema::ValidationError, "#{JSON.generate(document)} is not of type \"integer\"")
    end
  end

  it "resolves the meta-schema of a Hash that has no JSON form" do
    schema = { "$schema" => "http://127.0.0.1:#{server.addr[1]}/meta", "x-vendor" => Object.new }
    expect(JSONSchema::Meta.valid?(schema)).to be false
    expect { JSONSchema::Meta.validate!(schema) }.to raise_error(TypeError, "Unsupported type: 'Object'")
  end

  it "resolves the meta-schema of a Hash that has no JSON form and a subschema of another draft" do
    schema = {
      "$schema" => "http://127.0.0.1:#{server.addr[1]}/meta",
      "$defs" => { "a" => { "$schema" => "http://json-schema.org/draft-04/schema#", "x-vendor" => Object.new } }
    }
    expect { JSONSchema::Meta.valid?(schema) }.to raise_error(TypeError, "Unsupported type: 'Object'")
    expect { JSONSchema::Meta.validate!(schema) }.to raise_error(TypeError, "Unsupported type: 'Object'")
  end

  it "resolves two references when the server closes a connection it did not announce as closed" do
    closing_server = TCPServer.new("127.0.0.1", 0)
    thread = Thread.new do
      loop do
        client = closing_server.accept
        while (line = client.gets) && line != "\r\n"; end
        client.write("HTTP/1.1 200 OK\r\nContent-Length: 18\r\n\r\n{\"type\":\"integer\"}")
        # Keeps the GVL, so the retrieval has its answer but can not go on before the connection is closed
        answered = Process.clock_gettime(Process::CLOCK_MONOTONIC)
        nil while Process.clock_gettime(Process::CLOCK_MONOTONIC) - answered < 0.05
        client.close
      end
    end
    uri = "http://127.0.0.1:#{closing_server.addr[1]}"
    schema = { "allOf" => [{ "$ref" => "#{uri}/1" }, { "$ref" => "#{uri}/2" }] }
    options = JSONSchema::HttpOptions.new(timeout: 30.0)
    expect(JSONSchema.validator_for(schema, http_options: options).valid?("a")).to be false
  ensure
    thread.kill
    closing_server.close
  end
end

RSpec.describe "an exception that reaches a thread while it retrieves a document" do
  let(:server) { TCPServer.new("127.0.0.1", 0) }
  let(:uri) { "http://127.0.0.1:#{server.addr[1]}/item" }
  let(:schema) { { "$ref" => uri } }
  let(:two_references) { { "allOf" => [{ "$ref" => uri }, { "$ref" => "#{uri}/2" }] } }
  let(:requests) { Queue.new }

  # Answers once the block in `requests` returns, so the retrieval always outlasts what the block does
  around do |example|
    thread = Thread.new do
      loop do
        client = server.accept
        while (line = client.gets) && line != "\r\n"; end
        requests.pop(true).call unless requests.empty?
        body = '{"type": "integer"}'
        client.write(
          "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n" \
          "Content-Length: #{body.bytesize}\r\nConnection: close\r\n\r\n#{body}"
        )
        client.close
      end
    end
    example.run
  ensure
    thread.kill
    server.close
  end

  def outcome
    yield
  rescue Exception => e # rubocop:disable Lint/RescueException
    [e.class, e.message]
  end

  def interrupt_during_retrieval(&block)
    thread = Thread.current
    requests << -> { thread.raise(Interrupt, "stop") }
    outcome(&block)
  end

  {
    "validator_for" => ->(uri) { JSONSchema.validator_for({ "$ref" => uri }) },
    "validator_for with http_options" => lambda { |uri|
      JSONSchema.validator_for({ "$ref" => uri }, http_options: JSONSchema::HttpOptions.new(timeout: 30.0))
    },
    "Meta.valid? of a Hash" => ->(uri) { JSONSchema::Meta.valid?({ "$schema" => uri }) },
    "Meta.valid? of JSON text" => ->(uri) { JSONSchema::Meta.valid?(JSON.generate("$schema" => uri)) },
    "Meta.valid? of a Hash without a JSON form" =>
      ->(uri) { JSONSchema::Meta.valid?({ "$schema" => uri, "x-vendor" => Object.new }) },
    "Meta.validate! of a Hash" => ->(uri) { JSONSchema::Meta.validate!({ "$schema" => uri }) },
    "Meta.validate! of a Hash without a JSON form" =>
      ->(uri) { JSONSchema::Meta.validate!({ "$schema" => uri, "x-vendor" => Object.new }) },
    "Meta.validate! of JSON text" => ->(uri) { JSONSchema::Meta.validate!(JSON.generate("$schema" => uri)) }
  }.each do |target_name, call|
    it "passes through #{target_name}" do
      expect(interrupt_during_retrieval { call.call(uri) }).to eq([Interrupt, "stop"])
    end
  end

  {
    "validator_for" => ->(uri) { JSONSchema.validator_for({ "$ref" => uri }).valid?("a") },
    "Meta.valid?" => ->(uri) { JSONSchema::Meta.valid?({ "$schema" => uri }) }
  }.each do |target_name, call|
    it "comes from Timeout.timeout around #{target_name}" do
      thread = Thread.current
      raised = false
      requests << -> { sleep 0.01 until raised || thread.pending_interrupt? }
      expect { Timeout.timeout(0.05) { call.call(uri) } }.to raise_error(Timeout::Error, "execution expired")
      raised = true
      requests.clear
      expect(call.call(uri)).to be false
    end

    it "ends a killed thread in #{target_name}" do
      steps = []
      Thread.new do
        thread = Thread.current
        requests << -> { thread.kill }
        call.call(uri)
        steps << :continued
      ensure
        steps << :ensure
      end.join
      expect(steps).to eq([:ensure])
      expect(call.call(uri)).to be false
    end

    it "reaches the rescue of another thread in #{target_name}" do
      result = Thread.new { interrupt_during_retrieval { call.call(uri) } }.value
      expect(result).to eq([Interrupt, "stop"])
      expect(call.call(uri)).to be false
    end

    it "waits until #{target_name} returns when it is masked" do
      result = nil
      raised = outcome do
        Thread.handle_interrupt(Interrupt => :never) do
          result = interrupt_during_retrieval { call.call(uri) }
        end
      end
      expect([result, raised]).to eq([false, [Interrupt, "stop"]])
    end

    it "leaves #{target_name} running when a signal handler returns" do
      signals = 0
      previous = trap("USR1") { signals += 1 }
      requests << -> { Process.kill("USR1", Process.pid) }
      expect([call.call(uri), signals]).to eq([false, 1])
    ensure
      trap("USR1", previous)
    end
  end

  it "stops at the first reference" do
    seen = 0
    thread = Thread.current
    requests << lambda {
      seen += 1
      thread.raise(Interrupt, "stop")
    }
    requests << -> { seen += 1 }
    expect([outcome { JSONSchema.validator_for(two_references) }, seen]).to eq([[Interrupt, "stop"], 1])
  end

  it "leaves the other references to resolve when it is masked" do
    result = nil
    raised = outcome do
      Thread.handle_interrupt(Interrupt => :never) do
        result = interrupt_during_retrieval { JSONSchema.validator_for(two_references).valid?("a") }
      end
    end
    expect([result, raised]).to eq([false, [Interrupt, "stop"]])
  end

  it "waits for the document while signals keep arriving" do
    signals = 0
    # Stays installed: Ruby can handle a signal after the sender exits, and the default handler ends the process
    trap("USR1") { signals += 1 }
    sender = spawn("count=0; while [ $count -lt 20000 ] && kill -USR1 #{Process.pid}; do count=$((count + 1)); done")
    sleep 0.01 until signals.positive?
    expect(Array.new(5) { JSONSchema.validator_for(schema).valid?("a") }).to eq([false] * 5)
  ensure
    Process.wait(sender)
  end

  {
    "Thread#raise" => ->(thread) { thread.raise(Interrupt, "stop") },
    "Thread#kill" => lambda(&:kill)
  }.each do |interrupt_name, interrupt|
    it "releases the callbacks of the validator after #{interrupt_name}" do
      references = Array.new(10) do
        check = ->(value) { value == uri }
        Thread.new do
          thread = Thread.current
          requests << -> { interrupt.call(thread) }
          outcome { JSONSchema.validator_for(schema, formats: { "custom" => check }) }
        end.join
        WeakRef.new(check)
      end
      GC.start(full_mark: true, immediate_sweep: true)
      expect(references.count(&:weakref_alive?)).to be <= 2
    end
  end

  it "keeps the error of the validation that called Meta.valid?" do
    document = { "$schema" => uri }
    interrupt = -> { interrupt_during_retrieval { JSONSchema::Meta.valid?(document) } }
    keyword = Class.new do
      define_method(:initialize) { |*| nil }
      define_method(:validate) { |_instance| interrupt.call }
    end
    schema = { "properties" => { "a" => { "type" => "string" }, "b" => { "custom" => true } } }
    expect { JSONSchema.each_error(schema, { "a" => Object.new, "b" => 1 }, keywords: { "custom" => keyword }) }
      .to raise_error(TypeError, "Unsupported type: 'Object'")
  end
end

RSpec.describe "an exception that reaches a thread while the server does not answer" do
  let(:server) { TCPServer.new("127.0.0.1", 0) }
  let(:schema) { { "$ref" => "http://127.0.0.1:#{server.addr[1]}/item" } }

  after { server.close }

  # Whether the client closes the connection; the document it asked for is only sent after waiting for that
  def closed_by_client(partial_answer: "")
    client = server.accept
    while (line = client.gets) && line != "\r\n"; end
    client.write(partial_answer)
    yield
    closed = !client.wait_readable(10).nil?
    client.write("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}") unless closed
    closed
  ensure
    client.close
  end

  def outcome
    yield
  rescue Exception => e # rubocop:disable Lint/RescueException
    [e.class, e.message]
  end

  {
    "by default" => {},
    "with http_options" => { http_options: JSONSchema::HttpOptions.new(timeout: 60.0) }
  }.each do |options_name, options|
    it "ends the request #{options_name}" do
      thread = Thread.current
      closed = Thread.new { closed_by_client { thread.raise(Interrupt, "stop") } }
      result = outcome { JSONSchema.validator_for(schema, **options) }
      expect([result, closed.value]).to eq([[Interrupt, "stop"], true])
    end
  end

  it "ends the request while its answer arrives" do
    thread = Thread.current
    answer = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{"
    closed = Thread.new { closed_by_client(partial_answer: answer) { thread.raise(Interrupt, "stop") } }
    result = outcome { JSONSchema.validator_for(schema) }
    expect([result, closed.value]).to eq([[Interrupt, "stop"], true])
  end

  it "ends the request of a killed thread" do
    steps = []
    thread = Thread.new do
      JSONSchema.validator_for(schema)
      steps << :continued
    ensure
      steps << :ensure
    end
    closed = closed_by_client { thread.kill }
    thread.join
    expect([steps, closed]).to eq([[:ensure], true])
  end

  it "leaves a file that is still being written" do
    thread = Thread.current
    returned = Queue.new
    Dir.mktmpdir do |directory|
      path = File.join(directory, "item.json")
      File.mkfifo(path)
      writer = Thread.new do
        # Opens once the retrieval reads the file
        File.open(path, "w") do
          thread.raise(Interrupt, "stop")
          returned.pop(timeout: 10)
        end
      end
      result = outcome { JSONSchema.validator_for({ "$ref" => "file://#{path}" }) }
      returned << true
      expect([result, writer.value]).to eq([[Interrupt, "stop"], true])
    end
  end
end
