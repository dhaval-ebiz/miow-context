// Simple test for autonomous system
use miow_llm::{GeminiClient, LLMProvider};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("🚀 Starting Autonomous System Test");

    // Test autonomous task planning
    let llm = GeminiClient::new(std::env::var("GEMINI_API_KEY")?);

    let plan_prompt = format!(
        "Autonomously analyze task '{}' in Node.js/TypeScript backend project.\n
        - Detect task requirements autonomously (e.g., upload needs file handling, cloud storage)\n
        - Search codebase autonomously: What services/utilities exist? (no hardcoded lists)\n
        - Make own decisions: If service exists, plan to reuse; if not, plan to add\n
        - No biases: Adapt to patterns, suggest alternatives\n
        - Output JSON: {{ requirements: ['req1'], existing_services: ['service1'], plan: 'detailed plan', decisions: ['decision1'] }}",
        "create API endpoint for uploading photos"
    );

    println!("🤖 LLM Planning Response:");
    let response = llm.generate(&plan_prompt).await?;
    println!("{}", response.content);

    println!("\n✅ Autonomous System Test Complete - LLM makes its own decisions!");
    Ok(())
}
