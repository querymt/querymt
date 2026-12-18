import Foundation

// The request JSON produced by `request.rs`. Keys are snake_case on the wire
// and decoded with `.convertFromSnakeCase`.

public struct AfmRequest: Decodable, Equatable {
    public var model: String
    public var adapterPath: String?
    public var instructions: String?
    public var turns: [AfmTurn]
    public var prompt: String
    public var tools: [AfmToolSpec]
    public var outputSchema: SchemaIR?
    public var options: AfmOptions
    public var stream: Bool
    public var waitTimeoutSecs: UInt64?
    public var spotlight: AfmSpotlight?

    public static func decode(_ data: Data) throws -> AfmRequest {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try decoder.decode(AfmRequest.self, from: data)
    }
}

public struct AfmTurn: Decodable, Equatable {
    /// `user`, `assistant`, `tool_calls` or `tool_result`.
    public var role: String
    public var text: String?
    public var calls: [AfmCall]?
    public var id: String?
    public var name: String?
}

public struct AfmCall: Decodable, Equatable {
    public var id: String
    public var name: String
    /// Arguments as a JSON object string.
    public var arguments: String
}

public struct AfmToolSpec: Decodable, Equatable {
    public var name: String
    public var description: String
    public var schema: SchemaIR
}

public struct AfmOptions: Decodable, Equatable {
    public var temperature: Double?
    public var sampling: AfmSampling?
    public var maxTokens: Int?
}

public struct AfmSampling: Decodable, Equatable {
    /// `greedy`, `top_k` or `top_p`.
    public var mode: String
    public var k: Int?
    public var p: Double?
    public var seed: UInt64?
}

public struct AfmSpotlight: Decodable, Equatable {
    public var scopes: [String]
    public var limit: Int
}

// MARK: Schema IR (design D6)

public struct SchemaIR: Decodable, Equatable {
    public var root: SchemaNode
    /// An array rather than a map, because `convertFromSnakeCase` would rewrite map keys.
    public var defs: [SchemaDef]
}

public struct SchemaDef: Decodable, Equatable {
    public var name: String
    public var node: SchemaNode
}

public struct SchemaProperty: Decodable, Equatable {
    public var name: String
    public var description: String?
    public var optional: Bool
    public var schema: SchemaNode
}

public indirect enum SchemaNode: Decodable, Equatable {
    case object(name: String?, description: String?, properties: [SchemaProperty])
    case array(items: SchemaNode, min: Int?, max: Int?)
    case string(enumValues: [String]?)
    case number
    case integer
    case boolean
    case anyOf([SchemaNode])
    case ref(String)

    private enum Keys: String, CodingKey {
        case kind, name, description, properties, items, min, max, choices
        case enumValues = "enum"
    }

    public init(from decoder: Decoder) throws {
        // `convertFromSnakeCase` leaves these single-word keys unchanged.
        let c = try decoder.container(keyedBy: Keys.self)
        let kind = try c.decode(String.self, forKey: .kind)
        switch kind {
        case "object":
            self = .object(
                name: try c.decodeIfPresent(String.self, forKey: .name),
                description: try c.decodeIfPresent(String.self, forKey: .description),
                properties: try c.decodeIfPresent([SchemaProperty].self, forKey: .properties) ?? []
            )
        case "array":
            self = .array(
                items: try c.decode(SchemaNode.self, forKey: .items),
                min: try c.decodeIfPresent(Int.self, forKey: .min),
                max: try c.decodeIfPresent(Int.self, forKey: .max)
            )
        case "string":
            self = .string(enumValues: try c.decodeIfPresent([String].self, forKey: .enumValues))
        case "number": self = .number
        case "integer": self = .integer
        case "boolean": self = .boolean
        case "any_of":
            self = .anyOf(try c.decode([SchemaNode].self, forKey: .choices))
        case "ref":
            self = .ref(try c.decode(String.self, forKey: .name))
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .kind, in: c, debugDescription: "unknown schema node kind \(kind)")
        }
    }
}
