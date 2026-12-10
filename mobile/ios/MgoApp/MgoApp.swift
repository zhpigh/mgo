// SPDX-License-Identifier: Apache-2.0

import SwiftUI

@main
struct MgoApp: App {
    @StateObject private var engine = MgoMobileEngine()

    var body: some Scene {
        WindowGroup {
            ContentView(engine: engine)
                .onAppear {
                    if MgoVerifyDriver.requestedMode != nil {
                        MgoVerifyDriver.shared.runIfRequested()
                    } else {
                        engine.start(nodeName: UIDevice.current.name, enableLanDiscovery: true)
                    }
                }
        }
    }
}
