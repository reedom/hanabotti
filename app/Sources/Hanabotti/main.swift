import AppKit

// Without a service to film, the app ends before anything shows.
_ = ServiceClient.place
let application = NSApplication.shared
let delegate = AppDelegate()
application.delegate = delegate
application.setActivationPolicy(.regular)
application.run()
